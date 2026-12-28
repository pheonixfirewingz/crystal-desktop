//! BlueZ over the system bus: adapter power, discovery, pairing with a
//! confirmation/PIN agent, and connecting known devices.
//!
//! Like [`super::nm::NetworkManager`], [`Bluetooth`] is a state machine over
//! a shared [`Bus`]. The shell's light mode follows only the adapter's
//! power; Refract's full mode also tracks devices, discovers while its page
//! is open, and answers BlueZ's pairing questions through [`Prompt`].
use super::bus::{Bus, DBUS, Kind, Message, OBJECT_MANAGER, PROPERTIES, error_of};
use super::value::Value;
use std::collections::BTreeMap;
use std::io;

pub const SERVICE: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
const AGENT_MANAGER: &str = "org.bluez.AgentManager1";
const AGENT: &str = "org.bluez.Agent1";
/// The object Crystal's pairing agent answers on.
pub const AGENT_PATH: &str = "/org/crystal/BluetoothAgent";
const MAX_DEVICES: usize = 128;
const MAX_PENDING: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub path: String,
    pub address: String,
    /// The remote name; empty when the device never sent one.
    pub name: String,
    pub alias: String,
    pub icon: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub battery: Option<u8>,
    pub rssi: Option<i16>,
}

impl BluetoothDevice {
    pub fn label(&self) -> &str {
        if self.alias.is_empty() {
            &self.address
        } else {
            &self.alias
        }
    }

    /// Whether Refract lists the device: known, or in range with a name.
    fn listed(&self) -> bool {
        self.paired || !self.name.is_empty()
    }

    /// What the shell shows of a device.
    fn summary(&self) -> (bool, Option<u8>, &str, &str) {
        (self.connected, self.battery, &self.alias, &self.icon)
    }

    pub fn kind(&self) -> &'static str {
        match self.icon.as_str() {
            "audio-headphones" | "audio-headset" => "Headphones",
            "audio-card" | "audio-speakers" => "Speaker",
            "input-keyboard" => "Keyboard",
            "input-mouse" => "Mouse",
            "input-gaming" => "Game controller",
            "input-tablet" => "Tablet",
            "phone" => "Phone",
            "computer" => "Computer",
            "camera-video" | "camera-photo" => "Camera",
            "printer" => "Printer",
            _ => "Device",
        }
    }
}

/// A question BlueZ asked the agent during pairing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentRequest {
    /// Both sides show `passkey`; the user confirms they match.
    Confirm { device: String, passkey: u32 },
    /// Accept pairing without a code.
    Authorize { device: String },
    /// Allow a paired but untrusted device to use a service.
    Service { device: String },
    /// Type the PIN shown on, or printed for, the device.
    PinCode { device: String },
    /// Type the six-digit passkey shown on the device.
    Passkey { device: String },
    /// Type `code` on the device (a keyboard).
    Display { device: String, code: String },
}

impl AgentRequest {
    pub fn device(&self) -> &str {
        match self {
            Self::Confirm { device, .. }
            | Self::Authorize { device }
            | Self::Service { device }
            | Self::PinCode { device }
            | Self::Passkey { device }
            | Self::Display { device, .. } => device,
        }
    }

    /// Whether the answer is typed text.
    pub fn needs_text(&self) -> bool {
        matches!(self, Self::PinCode { .. } | Self::Passkey { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    pub request: AgentRequest,
    call: Option<Message>,
}

#[derive(Clone, Debug)]
enum Pending {
    Objects,
    Pair(String),
    Trust(String),
    Connect(String),
    Disconnect(String),
    Action(&'static str),
    /// `GetNameOwner(org.bluez)`: who may call the agent.
    Owner,
    Ignore,
}

#[derive(Default)]
pub struct Bluetooth {
    full: bool,
    /// BlueZ answered on the bus.
    pub present: bool,
    adapter: Option<String>,
    pub powered: bool,
    pub discovering: bool,
    pub discoverable: bool,
    /// The name nearby devices see.
    pub alias: String,
    devices: BTreeMap<String, BluetoothDevice>,
    pending: Vec<(u32, Pending)>,
    pub prompt: Option<Prompt>,
    /// A device with an operation in flight and what is happening.
    pub busy: Option<(String, &'static str)>,
    pub error: Option<String>,
    discovery_requested: bool,
    made_discoverable: bool,
    /// The unique bus name of bluetoothd. The agent answers only it: the
    /// bus policy is not trusted to keep other peers from asking for PINs.
    service_owner: Option<String>,
    /// Light mode while the adapter discovers: the `Device1` match is one
    /// rule per kept device instead of one for every device, so the
    /// signal-strength changes of devices in range do not wake the shell.
    /// Holds the paths matched.
    narrowed: Option<Vec<String>>,
}

impl std::fmt::Debug for Bluetooth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bluetooth")
            .field("present", &self.present)
            .field("powered", &self.powered)
            .field("discovering", &self.discovering)
            .field("discoverable", &self.discoverable)
            .field("devices", &self.devices.len())
            .finish_non_exhaustive()
    }
}

impl Bluetooth {
    pub fn light() -> Self {
        Self::default()
    }

    pub fn full() -> Self {
        Self {
            full: true,
            ..Self::default()
        }
    }

    pub fn start(&mut self, bus: &mut Bus) -> io::Result<()> {
        let sender = format!("type='signal',sender='{SERVICE}'");
        bus.add_match(&format!("{sender},interface='{OBJECT_MANAGER}'"))?;
        if self.full {
            bus.add_match(&format!(
                "{sender},interface='{PROPERTIES}',member='PropertiesChanged'"
            ))?;
            bus.call(
                DBUS,
                "/org/freedesktop/DBus",
                DBUS,
                "GetNameOwner",
                &[Value::str(SERVICE)],
            )
            .map(|serial| self.expect(serial, Pending::Owner))?;
            bus.call(
                SERVICE,
                "/org/bluez",
                AGENT_MANAGER,
                "RegisterAgent",
                &[Value::path(AGENT_PATH), Value::str("KeyboardDisplay")],
            )
            .map(|serial| self.expect(serial, Pending::Ignore))?;
            bus.call(
                SERVICE,
                "/org/bluez",
                AGENT_MANAGER,
                "RequestDefaultAgent",
                &[Value::path(AGENT_PATH)],
            )
            .map(|serial| self.expect(serial, Pending::Ignore))?;
        } else {
            // The shell follows the adapter, and connected devices for
            // their battery levels.
            for interface in [ADAPTER, DEVICE, BATTERY] {
                bus.add_match(&light_rule(interface, None))?;
            }
        }
        bus.add_match(&format!(
            "type='signal',sender='{DBUS}',interface='{DBUS}',member='NameOwnerChanged',arg0='{SERVICE}'"
        ))?;
        self.refresh(bus)
    }

    /// Light mode: narrows the `Device1` match while the adapter discovers
    /// (when every device in range reports its signal strength) and
    /// widens it again after, reading the devices whole to catch a
    /// connection made meanwhile by a device it did not keep.
    fn follow_discovery(&mut self, bus: &mut Bus) -> io::Result<()> {
        if self.full {
            return Ok(());
        }
        match (self.discovering, self.narrowed.is_some()) {
            (true, false) => {
                let paths: Vec<String> = self.devices.keys().cloned().collect();
                for path in &paths {
                    bus.add_match(&light_rule(DEVICE, Some(path)))?;
                }
                bus.remove_match(&light_rule(DEVICE, None))?;
                self.narrowed = Some(paths);
            }
            (false, true) => {
                bus.add_match(&light_rule(DEVICE, None))?;
                for path in self.narrowed.take().unwrap_or_default() {
                    bus.remove_match(&light_rule(DEVICE, Some(&path)))?;
                }
                self.refresh(bus)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// While narrowed, also matches `path`, a device just kept.
    fn match_kept(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        if let Some(paths) = &mut self.narrowed
            && self.devices.contains_key(path)
            && paths.len() < MAX_DEVICES
            && !paths.iter().any(|known| known == path)
        {
            bus.add_match(&light_rule(DEVICE, Some(path)))?;
            paths.push(path.to_owned());
        }
        Ok(())
    }

    fn refresh(&mut self, bus: &mut Bus) -> io::Result<()> {
        let serial = bus.call(SERVICE, "/", OBJECT_MANAGER, "GetManagedObjects", &[])?;
        self.expect(serial, Pending::Objects);
        Ok(())
    }

    /// Leaves the adapter as Refract found it before the page closes.
    pub fn stop(&mut self, bus: &mut Bus) {
        if let Some(adapter) = self.adapter.clone()
            && self.made_discoverable
            && self.powered
        {
            let _ = bus.call_no_reply(
                SERVICE,
                &adapter,
                PROPERTIES,
                "Set",
                &[
                    Value::str(ADAPTER),
                    Value::str("Discoverable"),
                    Value::variant(Value::Bool(false)),
                ],
            );
        }
        if let Some(prompt) = self.prompt.take()
            && let Some(call) = prompt.call
        {
            let _ = bus.reply_error(&call, "org.bluez.Error.Canceled", "Settings closed");
        }
    }

    fn expect(&mut self, serial: u32, pending: Pending) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        self.pending.push((serial, pending));
    }

    pub fn has_adapter(&self) -> bool {
        self.adapter.is_some()
    }

    /// Known devices first (connected leading), then devices in range that
    /// sent a name, strongest first.
    pub fn devices(&self) -> Vec<&BluetoothDevice> {
        let mut devices: Vec<_> = self
            .devices
            .values()
            .filter(|device| device.listed())
            .collect();
        devices.sort_by(|a, b| {
            b.paired
                .cmp(&a.paired)
                .then(b.connected.cmp(&a.connected))
                .then(b.rssi.unwrap_or(i16::MIN).cmp(&a.rssi.unwrap_or(i16::MIN)))
                .then(a.label().cmp(b.label()))
        });
        devices
    }

    /// Connected devices that report a battery level, by name.
    pub fn batteries(&self) -> Vec<&BluetoothDevice> {
        let mut devices: Vec<_> = self
            .devices
            .values()
            .filter(|device| device.connected && device.battery.is_some())
            .collect();
        devices.sort_by(|a, b| a.label().cmp(b.label()));
        devices
    }

    pub fn device(&self, path: &str) -> Option<&BluetoothDevice> {
        self.devices.get(path)
    }

    /// Switches the radio, lifting a soft rfkill block first so the switch
    /// works after airplane mode.
    pub fn set_powered(&mut self, bus: &mut Bus, powered: bool) -> io::Result<()> {
        if powered
            && let Ok(mut rfkill) = crystal_sys::rfkill::Rfkill::open()
            && rfkill.radios().iter().any(|radio| {
                radio.kind == crystal_sys::rfkill::RadioKind::Bluetooth && radio.soft_blocked
            })
        {
            rfkill.set_blocked(Some(crystal_sys::rfkill::RadioKind::Bluetooth), false)?;
        }
        let Some(adapter) = self.adapter.clone() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "No Bluetooth adapter is available",
            ));
        };
        let serial = bus.set(SERVICE, &adapter, ADAPTER, "Powered", Value::Bool(powered))?;
        self.expect(serial, Pending::Action("Bluetooth could not be switched"));
        Ok(())
    }

    /// Connects a known device, or pairs, trusts, and connects a new one.
    pub fn connect(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        let device = self
            .devices
            .get(path)
            .ok_or_else(|| io::Error::other("The device is no longer available"))?;
        self.error = None;
        if device.paired {
            let serial = bus.call(SERVICE, path, DEVICE, "Connect", &[])?;
            self.expect(serial, Pending::Connect(path.into()));
            self.busy = Some((path.into(), "Connecting…"));
        } else {
            let serial = bus.call(SERVICE, path, DEVICE, "Pair", &[])?;
            self.expect(serial, Pending::Pair(path.into()));
            self.busy = Some((path.into(), "Pairing…"));
        }
        Ok(())
    }

    pub fn disconnect(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        let serial = bus.call(SERVICE, path, DEVICE, "Disconnect", &[])?;
        self.expect(serial, Pending::Disconnect(path.into()));
        self.busy = Some((path.into(), "Disconnecting…"));
        Ok(())
    }

    /// Unpairs and forgets a device.
    pub fn remove(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        let adapter = self
            .adapter
            .clone()
            .ok_or_else(|| io::Error::other("No Bluetooth adapter is available"))?;
        let serial = bus.call(
            SERVICE,
            &adapter,
            ADAPTER,
            "RemoveDevice",
            &[Value::path(path)],
        )?;
        self.expect(serial, Pending::Action("Could not remove the device"));
        Ok(())
    }

    /// Answers the open prompt. `text` carries a typed PIN or passkey.
    pub fn accept(&mut self, bus: &mut Bus, text: Option<&str>) -> io::Result<()> {
        let Some(prompt) = self.prompt.take() else {
            return Ok(());
        };
        let Some(call) = prompt.call else {
            return Ok(());
        };
        match prompt.request {
            AgentRequest::PinCode { .. } => {
                let pin = text.unwrap_or_default().trim();
                if pin.is_empty() || pin.len() > 16 {
                    bus.reply_error(&call, "org.bluez.Error.Rejected", "No PIN entered")?;
                } else {
                    bus.reply(&call, &[Value::str(pin)])?;
                }
            }
            AgentRequest::Passkey { .. } => {
                match text.and_then(|text| text.trim().parse::<u32>().ok()) {
                    Some(passkey) if passkey <= 999_999 => {
                        bus.reply(&call, &[Value::U32(passkey)])?
                    }
                    _ => {
                        bus.reply_error(&call, "org.bluez.Error.Rejected", "No passkey entered")?
                    }
                }
            }
            _ => bus.reply(&call, &[])?,
        }
        Ok(())
    }

    pub fn reject(&mut self, bus: &mut Bus) -> io::Result<()> {
        if let Some(prompt) = self.prompt.take()
            && let Some(call) = prompt.call
        {
            bus.reply_error(&call, "org.bluez.Error.Rejected", "Declined")?;
        }
        Ok(())
    }

    /// Applies one received message; returns whether visible state changed.
    pub fn handle(&mut self, bus: &mut Bus, message: &Message) -> io::Result<bool> {
        match message.kind {
            Some(Kind::Return | Kind::Error) => {
                let Some(index) = message
                    .reply_serial
                    .and_then(|serial| self.pending.iter().position(|(s, _)| *s == serial))
                else {
                    return Ok(false);
                };
                let (_, pending) = self.pending.remove(index);
                if message.kind == Some(Kind::Error) {
                    return Ok(self.failed(pending, message));
                }
                self.reply(bus, pending, &message.args)
            }
            Some(Kind::Signal) => self.signal(bus, message),
            Some(Kind::Call) if message.path == AGENT_PATH && self.full => self.agent(bus, message),
            Some(Kind::Call) if message.path == AGENT_PATH => {
                bus.reply_error(
                    message,
                    "org.bluez.Error.Rejected",
                    "No pairing window is open",
                )?;
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn failed(&mut self, pending: Pending, message: &Message) -> bool {
        let text = match message.error_name.as_str() {
            "org.bluez.Error.AuthenticationFailed" | "org.bluez.Error.AuthenticationRejected" => {
                "Pairing failed. Check the code and try again.".into()
            }
            "org.bluez.Error.AuthenticationCanceled" => "Pairing was cancelled".into(),
            "org.bluez.Error.AuthenticationTimeout" | "org.freedesktop.DBus.Error.NoReply" => {
                "The device did not answer in time".into()
            }
            "org.bluez.Error.ConnectionAttemptFailed" | "org.bluez.Error.Failed" => {
                format!("Could not connect: {}", error_of(message))
            }
            "org.bluez.Error.AlreadyConnected" | "org.bluez.Error.AlreadyExists" => String::new(),
            _ => error_of(message).to_string(),
        };
        match pending {
            Pending::Objects => {
                let changed = self.present || self.error.is_none();
                *self = Self {
                    full: self.full,
                    // Any failure here means nothing answers for org.bluez
                    // (not installed, or the unit is disabled).
                    error: Some("The Bluetooth service (bluetoothd) is not running".into()),
                    // Its rules stay until bluetoothd's name changes.
                    narrowed: self.narrowed.take(),
                    ..Self::default()
                };
                changed
            }
            Pending::Pair(path)
            | Pending::Trust(path)
            | Pending::Connect(path)
            | Pending::Disconnect(path) => {
                if self.busy.as_ref().is_some_and(|(busy, _)| *busy == path) {
                    self.busy = None;
                }
                self.prompt = None;
                if !text.is_empty() {
                    self.error = Some(text);
                }
                true
            }
            Pending::Action(context) => {
                self.error = Some(format!("{context}: {}", error_of(message)));
                true
            }
            Pending::Owner | Pending::Ignore => false,
        }
    }

    fn reply(&mut self, bus: &mut Bus, pending: Pending, args: &[Value]) -> io::Result<bool> {
        match pending {
            Pending::Objects => {
                self.present = true;
                self.error = None;
                self.devices.clear();
                self.adapter = None;
                for (path, interfaces) in args.first().map_or(&[][..], Value::entries) {
                    if let Some(path) = path.as_str() {
                        self.interfaces_added(path, interfaces);
                    }
                }
                self.sync_adapter(bus)?;
                if let Some(paths) = self.narrowed.clone() {
                    // Kept devices the refresh found: matched too.
                    let new: Vec<String> = self
                        .devices
                        .keys()
                        .filter(|path| !paths.contains(path))
                        .cloned()
                        .collect();
                    for path in new {
                        self.match_kept(bus, &path)?;
                    }
                }
                self.follow_discovery(bus)?;
                Ok(true)
            }
            Pending::Pair(path) => {
                // Trust the device so it may reconnect by itself, then connect.
                let serial = bus.set(SERVICE, &path, DEVICE, "Trusted", Value::Bool(true))?;
                self.expect(serial, Pending::Trust(path.clone()));
                self.busy = Some((path, "Connecting…"));
                Ok(true)
            }
            Pending::Trust(path) => {
                let serial = bus.call(SERVICE, &path, DEVICE, "Connect", &[])?;
                self.expect(serial, Pending::Connect(path));
                Ok(false)
            }
            Pending::Connect(path) | Pending::Disconnect(path) => {
                if self.busy.as_ref().is_some_and(|(busy, _)| *busy == path) {
                    self.busy = None;
                }
                Ok(true)
            }
            Pending::Owner => {
                self.service_owner = args.first().and_then(Value::as_str).map(str::to_owned);
                Ok(false)
            }
            Pending::Action(_) | Pending::Ignore => Ok(false),
        }
    }

    fn interfaces_added(&mut self, path: &str, interfaces: &Value) {
        if let Some(adapter) = interfaces.get(ADAPTER)
            && self
                .adapter
                .as_deref()
                .is_none_or(|current| current == path)
        {
            self.adapter = Some(path.into());
            self.adapter_properties(adapter);
        }
        let device = interfaces.get(DEVICE);
        // Without the full view only connected devices are kept, for their
        // battery levels in Quick Settings.
        if !self.full
            && !self.devices.contains_key(path)
            && device
                .and_then(|device| device.get("Connected"))
                .and_then(Value::as_bool)
                != Some(true)
        {
            return;
        }
        if device.is_none() && !self.devices.contains_key(path) {
            return;
        }
        if !self.devices.contains_key(path) && self.devices.len() >= MAX_DEVICES {
            return;
        }
        let entry = self
            .devices
            .entry(path.into())
            .or_insert_with(|| BluetoothDevice {
                path: path.into(),
                ..BluetoothDevice::default()
            });
        if let Some(device) = device {
            update_device(entry, device);
        }
        if let Some(battery) = interfaces.get(BATTERY) {
            update_battery(entry, battery);
        }
    }

    fn adapter_properties(&mut self, properties: &Value) {
        if let Some(powered) = properties.get("Powered").and_then(Value::as_bool) {
            self.powered = powered;
            if !powered {
                self.discovering = false;
                self.discovery_requested = false;
            }
        }
        if let Some(discovering) = properties.get("Discovering").and_then(Value::as_bool) {
            self.discovering = discovering;
        }
        if let Some(discoverable) = properties.get("Discoverable").and_then(Value::as_bool) {
            self.discoverable = discoverable;
        }
        if let Some(alias) = properties.get("Alias").and_then(Value::as_str) {
            self.alias = alias.chars().take(64).collect();
        }
    }

    /// Discovery and visibility follow the page: on while it is open and
    /// the radio is on.
    fn sync_adapter(&mut self, bus: &mut Bus) -> io::Result<()> {
        let Some(adapter) = self.adapter.clone() else {
            return Ok(());
        };
        if !self.full || !self.powered {
            return Ok(());
        }
        if !self.discovery_requested {
            self.discovery_requested = true;
            let serial = bus.call(SERVICE, &adapter, ADAPTER, "StartDiscovery", &[])?;
            self.expect(serial, Pending::Ignore);
        }
        if !self.discoverable && !self.made_discoverable {
            self.made_discoverable = true;
            let serial = bus.set(
                SERVICE,
                &adapter,
                ADAPTER,
                "Discoverable",
                Value::Bool(true),
            )?;
            self.expect(serial, Pending::Ignore);
        }
        Ok(())
    }

    fn signal(&mut self, bus: &mut Bus, message: &Message) -> io::Result<bool> {
        if message.is_signal(DBUS, "NameOwnerChanged") {
            if message.args.first().and_then(Value::as_str) != Some(SERVICE) {
                return Ok(false);
            }
            let owner = message
                .args
                .get(2)
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(paths) = self.narrowed.take() {
                for path in paths {
                    bus.remove_match(&light_rule(DEVICE, Some(&path)))?;
                }
                bus.add_match(&light_rule(DEVICE, None))?;
            }
            *self = Self {
                full: self.full,
                service_owner: (!owner.is_empty()).then(|| owner.to_owned()),
                ..Self::default()
            };
            if owner.is_empty() {
                self.error = Some("The Bluetooth service (bluetoothd) is not running".into());
            } else {
                // A restarted bluetoothd forgets agents and discovery.
                self.start(bus)?;
            }
            return Ok(true);
        }
        if message.is_signal(OBJECT_MANAGER, "InterfacesAdded") {
            let path = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            let had_adapter = self.adapter.is_some();
            let before = self.devices.get(path).cloned();
            if let Some(interfaces) = message.args.get(1) {
                self.interfaces_added(path, interfaces);
            }
            self.match_kept(bus, path)?;
            if !had_adapter && self.adapter.is_some() {
                self.sync_adapter(bus)?;
                return Ok(true);
            }
            let after = self.devices.get(path);
            if self.full {
                // A nameless device in range is not listed.
                return Ok(after.is_some_and(BluetoothDevice::listed)
                    || before.as_ref().is_some_and(BluetoothDevice::listed));
            }
            return Ok(after.map(BluetoothDevice::summary)
                != before.as_ref().map(BluetoothDevice::summary));
        }
        if message.is_signal(OBJECT_MANAGER, "InterfacesRemoved") {
            let path = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            let removed = message.args.get(1).map_or(&[][..], Value::items);
            let names: Vec<_> = removed.iter().filter_map(Value::as_str).collect();
            if names.contains(&ADAPTER) && self.adapter.as_deref() == Some(path) {
                self.adapter = None;
                self.powered = false;
                self.discovering = false;
                self.devices.clear();
                self.follow_discovery(bus)?;
                return Ok(true);
            }
            if names.contains(&DEVICE) {
                return Ok(self
                    .devices
                    .remove(path)
                    .is_some_and(|device| !self.full || device.listed()));
            }
            if names.contains(&BATTERY)
                && let Some(device) = self.devices.get_mut(path)
            {
                device.battery = None;
                return Ok(true);
            }
            return Ok(false);
        }
        if message.is_signal(PROPERTIES, "PropertiesChanged") {
            let interface = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(changed) = message.args.get(1) else {
                return Ok(false);
            };
            let path = message.path.as_str();
            match interface {
                ADAPTER if self.adapter.as_deref() == Some(path) => {
                    let was_powered = self.powered;
                    self.adapter_properties(changed);
                    if self.powered && !was_powered {
                        self.sync_adapter(bus)?;
                    }
                    self.follow_discovery(bus)?;
                    return Ok(true);
                }
                DEVICE | BATTERY => {
                    let connected = changed.get("Connected").and_then(Value::as_bool);
                    let Some(device) = self.devices.get_mut(path) else {
                        // A device just connected: the shell reads it whole.
                        if !self.full && interface == DEVICE && connected == Some(true) {
                            self.refresh(bus)?;
                        }
                        return Ok(false);
                    };
                    if !self.full && connected == Some(false) {
                        self.devices.remove(path);
                        return Ok(true);
                    }
                    let before = device.clone();
                    if interface == DEVICE {
                        update_device(device, changed);
                    } else {
                        update_battery(device, changed);
                    }
                    // Signal strength changes only matter to Refract's
                    // list, and only for devices it lists.
                    return Ok(if self.full {
                        *device != before && (device.listed() || before.listed())
                    } else {
                        device.summary() != before.summary()
                    });
                }
                _ => {}
            }
        }
        Ok(false)
    }

    fn agent(&mut self, bus: &mut Bus, call: &Message) -> io::Result<bool> {
        if self.service_owner.as_deref() != Some(call.sender.as_str()) {
            bus.reply_error(
                call,
                "org.freedesktop.DBus.Error.AccessDenied",
                "Only bluetoothd may call this agent",
            )?;
            return Ok(false);
        }
        if call.interface != AGENT {
            bus.reply_error(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown method",
            )?;
            return Ok(false);
        }
        let device_path = call
            .args
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default();
        let device = self
            .devices
            .get(device_path)
            .map_or_else(|| "A device".to_owned(), |device| device.label().to_owned());
        let request = match call.member.as_str() {
            "Release" => {
                bus.reply(call, &[])?;
                return Ok(false);
            }
            "Cancel" => {
                bus.reply(call, &[])?;
                return Ok(self.prompt.take().is_some());
            }
            "RequestPinCode" => AgentRequest::PinCode { device },
            "RequestPasskey" => AgentRequest::Passkey { device },
            "RequestConfirmation" => AgentRequest::Confirm {
                device,
                passkey: call.args.get(1).and_then(Value::as_u32).unwrap_or(0),
            },
            "RequestAuthorization" => AgentRequest::Authorize { device },
            "AuthorizeService" => {
                if self
                    .devices
                    .get(device_path)
                    .is_some_and(|device| device.paired && device.trusted)
                {
                    bus.reply(call, &[])?;
                    return Ok(false);
                }
                AgentRequest::Service { device }
            }
            "DisplayPinCode" | "DisplayPasskey" => {
                let code = match call.args.get(1) {
                    Some(Value::Str(pin)) => pin.chars().take(16).collect(),
                    Some(value) => format!("{:06}", value.as_u32().unwrap_or(0)),
                    None => String::new(),
                };
                bus.reply(call, &[])?;
                self.prompt = Some(Prompt {
                    request: AgentRequest::Display { device, code },
                    call: None,
                });
                return Ok(true);
            }
            _ => {
                bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "Unknown method",
                )?;
                return Ok(false);
            }
        };
        // One question at a time: a newer one replaces (and declines) the older.
        self.reject(bus)?;
        self.prompt = Some(Prompt {
            request,
            call: Some(call.clone()),
        });
        Ok(true)
    }
}

/// The shell's `PropertiesChanged` rule for `interface`, for one object
/// when `path` is given.
fn light_rule(interface: &str, path: Option<&str>) -> String {
    let path = path
        .map(|path| format!(",path='{path}'"))
        .unwrap_or_default();
    format!(
        "type='signal',sender='{SERVICE}',interface='{PROPERTIES}',member='PropertiesChanged'{path},arg0='{interface}'"
    )
}

fn update_device(device: &mut BluetoothDevice, properties: &Value) {
    let text = |name: &str, limit: usize| {
        properties
            .get(name)
            .and_then(Value::as_str)
            .map(|text| text.chars().take(limit).collect::<String>())
    };
    if let Some(address) = text("Address", 32) {
        device.address = address;
    }
    if let Some(name) = text("Name", 128) {
        device.name = name;
    }
    if let Some(alias) = text("Alias", 128) {
        device.alias = alias;
    }
    if let Some(icon) = text("Icon", 64) {
        device.icon = icon;
    }
    let flag = |name: &str| properties.get(name).and_then(Value::as_bool);
    if let Some(paired) = flag("Paired") {
        device.paired = paired;
    }
    if let Some(trusted) = flag("Trusted") {
        device.trusted = trusted;
    }
    if let Some(connected) = flag("Connected") {
        device.connected = connected;
    }
    if let Some(rssi) = properties.get("RSSI").and_then(Value::as_i64) {
        device.rssi = i16::try_from(rssi).ok();
    }
}

fn update_battery(device: &mut BluetoothDevice, properties: &Value) {
    if let Some(percent) = properties.get("Percentage").and_then(Value::as_u32) {
        device.battery = Some(percent.min(100) as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(path: &str, interfaces: Vec<(&str, Value)>) -> (Value, Value) {
        (
            Value::path(path),
            Value::Dict {
                key: "s".into(),
                value: "a{sv}".into(),
                entries: interfaces
                    .into_iter()
                    .map(|(name, properties)| (Value::str(name), properties))
                    .collect(),
            },
        )
    }

    fn reply(serial: u32, args: Vec<Value>) -> Message {
        Message {
            kind: Some(Kind::Return),
            reply_serial: Some(serial),
            args,
            ..Message::default()
        }
    }

    #[test]
    fn managed_objects_list_known_devices_first_and_hide_nameless_ones() {
        let (a, _b) = crystal_sys::net::UnixStream::pair().unwrap();
        let mut bus = Bus::for_test(a);
        let mut bluetooth = Bluetooth::full();
        bluetooth.expect(7, Pending::Objects);
        let objects = Value::Dict {
            key: "o".into(),
            value: "a{sa{sv}}".into(),
            entries: vec![
                object(
                    "/org/bluez/hci0",
                    vec![(
                        ADAPTER,
                        Value::properties([
                            ("Powered", Value::Bool(false)),
                            ("Alias", Value::str("crystal")),
                        ]),
                    )],
                ),
                object(
                    "/org/bluez/hci0/dev_1",
                    vec![
                        (
                            DEVICE,
                            Value::properties([
                                ("Alias", Value::str("Studio Headphones")),
                                ("Name", Value::str("Studio Headphones")),
                                ("Icon", Value::str("audio-headphones")),
                                ("Paired", Value::Bool(true)),
                                ("Connected", Value::Bool(true)),
                            ]),
                        ),
                        (
                            BATTERY,
                            Value::properties([("Percentage", Value::Byte(72))]),
                        ),
                    ],
                ),
                object(
                    "/org/bluez/hci0/dev_2",
                    vec![(
                        DEVICE,
                        Value::properties([
                            ("Alias", Value::str("AA-BB")),
                            ("RSSI", Value::I16(-40)),
                        ]),
                    )],
                ),
                object(
                    "/org/bluez/hci0/dev_3",
                    vec![(
                        DEVICE,
                        Value::properties([
                            ("Alias", Value::str("MX Keys")),
                            ("Name", Value::str("MX Keys")),
                            ("Icon", Value::str("input-keyboard")),
                            ("RSSI", Value::I16(-60)),
                        ]),
                    )],
                ),
            ],
        };
        assert!(
            bluetooth
                .handle(&mut bus, &reply(7, vec![objects]))
                .unwrap()
        );
        assert!(bluetooth.has_adapter() && !bluetooth.powered);
        assert_eq!(bluetooth.alias, "crystal");
        let devices = bluetooth.devices();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].label(), "Studio Headphones");
        assert_eq!(devices[0].kind(), "Headphones");
        assert_eq!(devices[0].battery, Some(72));
        assert_eq!(devices[1].kind(), "Keyboard");
        assert!(!devices[1].paired);

        // Signal strength redraws Refract only for a device it lists.
        let rssi = |path: &str, rssi: i16| Message {
            kind: Some(Kind::Signal),
            path: path.into(),
            interface: PROPERTIES.into(),
            member: "PropertiesChanged".into(),
            args: vec![
                Value::str(DEVICE),
                Value::properties([("RSSI", Value::I16(rssi))]),
            ],
            ..Message::default()
        };
        assert!(
            !bluetooth
                .handle(&mut bus, &rssi("/org/bluez/hci0/dev_2", -45))
                .unwrap()
        );
        assert!(
            bluetooth
                .handle(&mut bus, &rssi("/org/bluez/hci0/dev_3", -45))
                .unwrap()
        );
    }

    #[test]
    fn the_shell_keeps_connected_devices_for_their_batteries() {
        let (a, _b) = crystal_sys::net::UnixStream::pair().unwrap();
        let mut bus = Bus::for_test(a);
        let mut bluetooth = Bluetooth::light();
        bluetooth.expect(7, Pending::Objects);
        let objects = Value::Dict {
            key: "o".into(),
            value: "a{sa{sv}}".into(),
            entries: vec![
                object(
                    "/org/bluez/hci0/dev_1",
                    vec![
                        (
                            DEVICE,
                            Value::properties([
                                ("Alias", Value::str("Studio Headphones")),
                                ("Connected", Value::Bool(true)),
                            ]),
                        ),
                        (
                            BATTERY,
                            Value::properties([("Percentage", Value::Byte(72))]),
                        ),
                    ],
                ),
                object(
                    "/org/bluez/hci0/dev_3",
                    vec![(
                        DEVICE,
                        Value::properties([("Alias", Value::str("MX Keys"))]),
                    )],
                ),
            ],
        };
        bluetooth
            .handle(&mut bus, &reply(7, vec![objects]))
            .unwrap();
        let batteries = bluetooth.batteries();
        assert_eq!(batteries.len(), 1);
        assert_eq!(batteries[0].battery, Some(72));
        let changed = |interface: &str, properties: Value| Message {
            kind: Some(Kind::Signal),
            path: "/org/bluez/hci0/dev_1".into(),
            interface: PROPERTIES.into(),
            member: "PropertiesChanged".into(),
            args: vec![Value::str(interface), properties],
            ..Message::default()
        };
        // Signal strength alone does not redraw the shell.
        assert!(
            !bluetooth
                .handle(
                    &mut bus,
                    &changed(DEVICE, Value::properties([("RSSI", Value::I16(-50))]))
                )
                .unwrap()
        );
        assert!(
            bluetooth
                .handle(
                    &mut bus,
                    &changed(
                        BATTERY,
                        Value::properties([("Percentage", Value::Byte(60))])
                    )
                )
                .unwrap()
        );
        assert_eq!(bluetooth.batteries()[0].battery, Some(60));
        assert!(
            bluetooth
                .handle(
                    &mut bus,
                    &changed(
                        DEVICE,
                        Value::properties([("Connected", Value::Bool(false))])
                    )
                )
                .unwrap()
        );
        assert!(bluetooth.batteries().is_empty());
    }

    #[test]
    fn the_shell_narrows_its_device_match_while_the_adapter_discovers() {
        use std::io::Read;
        let (a, mut b) = crystal_sys::net::UnixStream::pair().unwrap();
        b.set_nonblocking(true).unwrap();
        let mut sent = move || {
            let mut text = Vec::new();
            let mut buffer = [0u8; 4096];
            while let Ok(read @ 1..) = b.read(&mut buffer) {
                text.extend_from_slice(&buffer[..read]);
            }
            String::from_utf8_lossy(&text).into_owned()
        };
        let mut bus = Bus::for_test(a);
        let mut bluetooth = Bluetooth::light();
        bluetooth.expect(7, Pending::Objects);
        let objects = Value::Dict {
            key: "o".into(),
            value: "a{sa{sv}}".into(),
            entries: vec![
                object(
                    "/org/bluez/hci0",
                    vec![(ADAPTER, Value::properties([("Powered", Value::Bool(true))]))],
                ),
                object(
                    "/org/bluez/hci0/dev_1",
                    vec![(
                        DEVICE,
                        Value::properties([("Connected", Value::Bool(true))]),
                    )],
                ),
            ],
        };
        bluetooth
            .handle(&mut bus, &reply(7, vec![objects]))
            .unwrap();
        assert_eq!(bluetooth.narrowed, None);
        sent();
        let adapter = |discovering: bool| Message {
            kind: Some(Kind::Signal),
            path: "/org/bluez/hci0".into(),
            interface: PROPERTIES.into(),
            member: "PropertiesChanged".into(),
            args: vec![
                Value::str(ADAPTER),
                Value::properties([("Discovering", Value::Bool(discovering))]),
            ],
            ..Message::default()
        };
        bluetooth.handle(&mut bus, &adapter(true)).unwrap();
        assert_eq!(
            bluetooth.narrowed.as_deref(),
            Some(&["/org/bluez/hci0/dev_1".to_owned()][..])
        );
        let rules = sent();
        assert!(rules.contains("AddMatch") && rules.contains("RemoveMatch"));
        assert!(rules.contains("path='/org/bluez/hci0/dev_1',arg0='org.bluez.Device1'"));

        bluetooth.handle(&mut bus, &adapter(false)).unwrap();
        assert_eq!(bluetooth.narrowed, None);
        let rules = sent();
        assert!(rules.contains("RemoveMatch") && rules.contains("GetManagedObjects"));
        assert!(
            bluetooth
                .pending
                .iter()
                .any(|(_, pending)| matches!(pending, Pending::Objects))
        );
    }

    #[test]
    fn agent_questions_wait_for_an_answer() {
        let (a, _b) = crystal_sys::net::UnixStream::pair().unwrap();
        let mut bus = Bus::for_test(a);
        let mut bluetooth = Bluetooth::full();
        let mut call = Message {
            kind: Some(Kind::Call),
            serial: 3,
            path: AGENT_PATH.into(),
            interface: AGENT.into(),
            member: "RequestConfirmation".into(),
            sender: ":1.2".into(),
            args: vec![Value::path("/org/bluez/hci0/dev_9"), Value::U32(123_456)],
            ..Message::default()
        };
        // Only bluetoothd's unique name may ask.
        assert!(!bluetooth.handle(&mut bus, &call).unwrap());
        assert!(bluetooth.prompt.is_none());
        bluetooth.service_owner = Some(":1.2".into());
        call.sender = ":1.3".into();
        assert!(!bluetooth.handle(&mut bus, &call).unwrap());
        call.sender = ":1.2".into();
        assert!(bluetooth.handle(&mut bus, &call).unwrap());
        assert_eq!(
            bluetooth.prompt.as_ref().map(|prompt| &prompt.request),
            Some(&AgentRequest::Confirm {
                device: "A device".into(),
                passkey: 123_456
            })
        );
        bluetooth.accept(&mut bus, None).unwrap();
        assert!(bluetooth.prompt.is_none());
        let light_call = Message {
            member: "RequestPinCode".into(),
            ..call
        };
        let mut light = Bluetooth::light();
        assert!(!light.handle(&mut bus, &light_call).unwrap());
        assert!(light.prompt.is_none());
    }
}
