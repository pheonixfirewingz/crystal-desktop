//! NetworkManager over the system bus: the Wi-Fi radio, the primary
//! connection, and (for Refract's Wi-Fi page) access points, saved
//! profiles, joining, and forgetting.
//!
//! [`NetworkManager`] is a state machine over a shared [`Bus`]: the owner
//! feeds it every received message and redraws when `handle` reports a
//! change. The light mode the shell uses subscribes only to the manager
//! object, so access-point strength updates never wake it.
use super::bus::{Bus, DBUS, Kind, Message, PROPERTIES, error_of};
use super::value::Value;
use std::collections::BTreeMap;
use std::io;

pub const SERVICE: &str = "org.freedesktop.NetworkManager";
const ROOT: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const MAX_ACCESS_POINTS: usize = 128;
const MAX_SAVED: usize = 128;
const MAX_PENDING: usize = 256;
/// `NM_DEVICE_TYPE_WIFI`.
const DEVICE_TYPE_WIFI: u32 = 2;
const STATE_ACTIVATED: u32 = 100;
const STATE_FAILED: u32 = 120;
const STATE_DISCONNECTED: u32 = 30;

/// What carries the default route.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Primary {
    #[default]
    None,
    Wifi(String),
    Wired,
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    Wep,
    /// WPA/WPA2 personal.
    Psk,
    /// WPA3 personal only.
    Sae,
    Enterprise,
}

impl Security {
    pub fn secured(self) -> bool {
        self != Self::Open
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AccessPoint {
    ssid: Vec<u8>,
    strength: u8,
    security: Security,
    frequency: u32,
}

/// One network in range, merged from the access points sharing its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    /// 0–100.
    pub strength: u8,
    pub security: Security,
    pub frequency: u32,
    pub saved: bool,
    pub active: bool,
}

impl Network {
    /// Signal bars, one to four.
    pub fn bars(&self) -> u8 {
        match self.strength {
            75.. => 4,
            50..=74 => 3,
            25..=49 => 2,
            _ => 1,
        }
    }

    pub fn band(&self) -> &'static str {
        match self.frequency {
            0 => "Wi-Fi",
            1..=3000 => "2.4 GHz",
            5925.. => "6 GHz",
            _ => "5 GHz",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Saved {
    path: String,
    ssid: Vec<u8>,
}

/// The current join attempt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    Connecting(String),
    Failed {
        ssid: String,
        message: String,
        /// The network asked for a (new) password.
        needs_password: bool,
    },
}

/// Result of asking to join a network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    Started,
    NeedsPassword,
    /// A WPA-Enterprise network: ask for a user name and password.
    NeedsSignIn,
}

/// What a new connection profile is created with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret<'a> {
    None,
    Password(&'a str),
    Enterprise(SignIn<'a>),
}

/// The inner method of a WPA-Enterprise (802.1X) sign-in. Both carry the
/// password with MSCHAPv2 inside a TLS tunnel, which covers eduroam and
/// almost every company network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EapMethod {
    Peap,
    Ttls,
}

impl EapMethod {
    pub const ALL: [Self; 2] = [Self::Peap, Self::Ttls];

    pub fn label(self) -> &'static str {
        match self {
            Self::Peap => "PEAP",
            Self::Ttls => "TTLS",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Peap => "peap",
            Self::Ttls => "ttls",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignIn<'a> {
    pub method: EapMethod,
    pub identity: &'a str,
    pub password: &'a str,
    /// The authentication server's domain. Given, the server's certificate
    /// must chain to a system CA and match it; empty, it is not checked.
    pub domain: &'a str,
}

type Sections = Vec<(&'static str, Value)>;

/// The settings of a new profile for `ssid`, or what is still needed
/// before one can be made.
pub fn connection_settings(
    ssid: &str,
    hidden: bool,
    security: Security,
    secret: &Secret<'_>,
) -> io::Result<Result<Sections, Join>> {
    let mut wireless = vec![
        ("ssid", Value::bytes(ssid.as_bytes())),
        ("mode", Value::str("infrastructure")),
    ];
    if hidden {
        wireless.push(("hidden", Value::Bool(true)));
    }
    let mut sections: Sections = vec![
        (
            "connection",
            Value::properties([
                ("id", Value::str(ssid)),
                ("type", Value::str("802-11-wireless")),
            ]),
        ),
        ("802-11-wireless", Value::properties(wireless)),
    ];
    match (security, secret) {
        (Security::Open, _) => {}
        (Security::Wep, _) => {
            return Err(io::Error::other("WEP networks are not supported"));
        }
        (Security::Enterprise, Secret::Enterprise(sign_in)) => {
            if sign_in.identity.is_empty() || sign_in.password.is_empty() {
                return Ok(Err(Join::NeedsSignIn));
            }
            let mut eap = vec![
                (
                    "eap",
                    Value::Array {
                        item: "s".into(),
                        items: vec![Value::str(sign_in.method.id())],
                    },
                ),
                ("identity", Value::str(sign_in.identity)),
                ("password", Value::str(sign_in.password)),
                ("phase2-auth", Value::str("mschapv2")),
            ];
            let domain = sign_in.domain.trim();
            if !domain.is_empty() {
                eap.push(("system-ca-certs", Value::Bool(true)));
                eap.push(("domain-suffix-match", Value::str(domain)));
            }
            sections.push((
                "802-11-wireless-security",
                Value::properties([("key-mgmt", Value::str("wpa-eap"))]),
            ));
            sections.push(("802-1x", Value::properties(eap)));
        }
        (Security::Enterprise, _) => return Ok(Err(Join::NeedsSignIn)),
        (_, Secret::Password(password)) => {
            if !(8..=63).contains(&password.len()) && password.len() != 64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Wi-Fi passwords have 8 to 63 characters",
                ));
            }
            sections.push((
                "802-11-wireless-security",
                Value::properties([
                    (
                        "key-mgmt",
                        Value::str(if security == Security::Sae {
                            "sae"
                        } else {
                            "wpa-psk"
                        }),
                    ),
                    ("psk", Value::str(*password)),
                ]),
            ));
        }
        (_, _) => return Ok(Err(Join::NeedsPassword)),
    }
    Ok(Ok(sections))
}

#[derive(Clone, Debug)]
enum Pending {
    Root,
    Devices,
    Device(String),
    Wireless,
    AccessPoint(String),
    Primary(String),
    PrimarySsid(String),
    Connections,
    Settings(String),
    Activate(String),
    Action(&'static str),
    Ignore,
}

#[derive(Default)]
pub struct NetworkManager {
    full: bool,
    /// NetworkManager answered on the bus.
    pub present: bool,
    pub wireless_enabled: Option<bool>,
    pub hardware_enabled: bool,
    pub primary: Primary,
    primary_path: String,
    device: Option<String>,
    pub device_state: u32,
    pub interface: String,
    active_ap: String,
    access_points: BTreeMap<String, AccessPoint>,
    saved: Vec<Saved>,
    pending: Vec<(u32, Pending)>,
    pub activity: Activity,
    /// A profile created for the current attempt, deleted if it fails so a
    /// mistyped password is never saved.
    created: Option<String>,
    pub error: Option<String>,
}

impl NetworkManager {
    /// The shell's view: radio state and primary connection only.
    pub fn light() -> Self {
        Self::default()
    }

    /// Refract's Wi-Fi page: also access points and saved networks.
    pub fn full() -> Self {
        Self {
            full: true,
            ..Self::default()
        }
    }

    pub fn start(&mut self, bus: &mut Bus) -> io::Result<()> {
        let sender = format!("type='signal',sender='{SERVICE}'");
        if self.full {
            bus.add_match(&format!(
                "{sender},interface='{PROPERTIES}',member='PropertiesChanged',path_namespace='{ROOT}'"
            ))?;
            bus.add_match(&format!("{sender},interface='{WIRELESS}'"))?;
            bus.add_match(&format!(
                "{sender},interface='{DEVICE}',member='StateChanged'"
            ))?;
            bus.add_match(&format!("{sender},interface='{SETTINGS}'"))?;
        } else {
            bus.add_match(&format!(
                "{sender},interface='{PROPERTIES}',member='PropertiesChanged',path='{ROOT}'"
            ))?;
        }
        bus.add_match(&format!(
            "type='signal',sender='{DBUS}',interface='{DBUS}',member='NameOwnerChanged',arg0='{SERVICE}'"
        ))?;
        self.refresh(bus)
    }

    fn refresh(&mut self, bus: &mut Bus) -> io::Result<()> {
        let serial = bus.get_all(SERVICE, ROOT, SERVICE)?;
        self.expect(serial, Pending::Root);
        if self.full {
            let serial = bus.call(SERVICE, ROOT, SERVICE, "GetDevices", &[])?;
            self.expect(serial, Pending::Devices);
            let serial = bus.call(SERVICE, SETTINGS_PATH, SETTINGS, "ListConnections", &[])?;
            self.expect(serial, Pending::Connections);
        }
        Ok(())
    }

    fn expect(&mut self, serial: u32, pending: Pending) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        self.pending.push((serial, pending));
    }

    /// The radio is usable: NetworkManager runs, the switch is on, and no
    /// hardware switch blocks it.
    pub fn enabled(&self) -> bool {
        self.wireless_enabled == Some(true) && self.hardware_enabled
    }

    pub fn has_wifi_device(&self) -> bool {
        self.device.is_some()
    }

    /// The connected network's name.
    pub fn connected_ssid(&self) -> Option<String> {
        if self.device_state != STATE_ACTIVATED {
            return None;
        }
        self.access_points
            .get(&self.active_ap)
            .map(|ap| ssid_text(&ap.ssid))
            .or_else(|| match &self.primary {
                Primary::Wifi(ssid) => Some(ssid.clone()),
                _ => None,
            })
    }

    pub fn known_networks(&self) -> usize {
        self.saved.len()
    }

    /// Networks in range, strongest first, the connected one leading.
    pub fn networks(&self) -> Vec<Network> {
        let active = self
            .access_points
            .get(&self.active_ap)
            .map(|ap| ap.ssid.clone());
        let mut networks: Vec<Network> = Vec::new();
        for ap in self.access_points.values() {
            if ap.ssid.is_empty() || ap.ssid.iter().all(|byte| *byte == 0) {
                continue;
            }
            let ssid = ssid_text(&ap.ssid);
            match networks.iter_mut().find(|network| network.ssid == ssid) {
                Some(network) if network.strength >= ap.strength => {}
                Some(network) => {
                    network.strength = ap.strength;
                    network.frequency = ap.frequency;
                    network.security = ap.security;
                }
                None => networks.push(Network {
                    saved: self.saved.iter().any(|saved| saved.ssid == ap.ssid),
                    active: self.device_state == STATE_ACTIVATED
                        && active.as_ref() == Some(&ap.ssid),
                    ssid,
                    strength: ap.strength,
                    security: ap.security,
                    frequency: ap.frequency,
                }),
            }
        }
        networks.sort_by(|a, b| {
            b.active
                .cmp(&a.active)
                .then(b.strength.cmp(&a.strength))
                .then(a.ssid.cmp(&b.ssid))
        });
        networks.truncate(48);
        networks
    }

    pub fn set_enabled(&mut self, bus: &mut Bus, enabled: bool) -> io::Result<()> {
        let serial = bus.set(
            SERVICE,
            ROOT,
            SERVICE,
            "WirelessEnabled",
            Value::Bool(enabled),
        )?;
        self.expect(serial, Pending::Action("Wi-Fi could not be switched"));
        Ok(())
    }

    /// Asks for a fresh scan. NetworkManager rate-limits scans itself.
    pub fn scan(&mut self, bus: &mut Bus) -> io::Result<()> {
        if let Some(device) = &self.device {
            let serial = bus.call(
                SERVICE,
                device,
                WIRELESS,
                "RequestScan",
                &[Value::properties([])],
            )?;
            self.expect(serial, Pending::Ignore);
        }
        Ok(())
    }

    /// The security of the strongest access point named `ssid`, if one is
    /// in range.
    pub fn security_of(&self, ssid: &str) -> Option<Security> {
        self.access_points
            .values()
            .filter(|ap| ap.ssid == ssid.as_bytes())
            .max_by_key(|ap| ap.strength)
            .map(|ap| ap.security)
    }

    /// Joins `ssid`: a saved profile is activated as is when no new secret
    /// is given; otherwise a new profile is created from `secret`. A secured
    /// network without a saved profile or secret reports what it needs.
    /// `hint` is the security of a hidden network, which is not in range
    /// to ask.
    pub fn join(
        &mut self,
        bus: &mut Bus,
        ssid: &str,
        secret: Secret<'_>,
        hidden: bool,
        hint: Option<Security>,
    ) -> io::Result<Join> {
        let device = self
            .device
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No Wi-Fi adapter"))?;
        let ap = self
            .access_points
            .iter()
            .filter(|(_, ap)| ap.ssid == ssid.as_bytes())
            .max_by_key(|(_, ap)| ap.strength)
            .map(|(path, ap)| (path.clone(), ap.security));
        let saved = self
            .saved
            .iter()
            .find(|saved| saved.ssid == ssid.as_bytes())
            .map(|saved| saved.path.clone());
        self.error = None;
        if let (Some(profile), Secret::None) = (&saved, &secret) {
            let specific = ap.as_ref().map_or("/", |(path, _)| path.as_str());
            let serial = bus.call(
                SERVICE,
                ROOT,
                SERVICE,
                "ActivateConnection",
                &[
                    Value::path(profile.as_str()),
                    Value::path(device),
                    Value::path(specific),
                ],
            )?;
            self.expect(serial, Pending::Activate(ssid.into()));
            self.activity = Activity::Connecting(ssid.into());
            return Ok(Join::Started);
        }
        let security = ap
            .as_ref()
            .map(|(_, security)| *security)
            .or(hint)
            .unwrap_or(match secret {
                Secret::None => Security::Open,
                Secret::Password(_) => Security::Psk,
                Secret::Enterprise(_) => Security::Enterprise,
            });
        let sections = match connection_settings(ssid, hidden, security, &secret)? {
            Ok(sections) => sections,
            Err(needed) => return Ok(needed),
        };
        if let Some(profile) = saved {
            // Replace the profile that holds the old secret.
            bus.call_no_reply(SERVICE, &profile, CONNECTION, "Delete", &[])?;
        }
        let specific = ap.map_or_else(|| "/".to_owned(), |(path, _)| path);
        let serial = bus.call(
            SERVICE,
            ROOT,
            SERVICE,
            "AddAndActivateConnection",
            &[
                Value::settings(sections),
                Value::path(device),
                Value::path(specific),
            ],
        )?;
        self.expect(serial, Pending::Activate(ssid.into()));
        self.activity = Activity::Connecting(ssid.into());
        Ok(Join::Started)
    }

    pub fn disconnect(&mut self, bus: &mut Bus) -> io::Result<()> {
        if let Some(device) = &self.device {
            let serial = bus.call(SERVICE, device, DEVICE, "Disconnect", &[])?;
            self.expect(serial, Pending::Action("Could not disconnect"));
        }
        Ok(())
    }

    /// Deletes every saved profile for `ssid`.
    pub fn forget(&mut self, bus: &mut Bus, ssid: &str) -> io::Result<()> {
        let paths: Vec<String> = self
            .saved
            .iter()
            .filter(|saved| saved.ssid == ssid.as_bytes())
            .map(|saved| saved.path.clone())
            .collect();
        for path in paths {
            let serial = bus.call(SERVICE, &path, CONNECTION, "Delete", &[])?;
            self.expect(serial, Pending::Action("Could not forget the network"));
        }
        Ok(())
    }

    pub fn clear_failure(&mut self) {
        if matches!(self.activity, Activity::Failed { .. }) {
            self.activity = Activity::Idle;
        }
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
                    return Ok(self.failed(bus, pending, message));
                }
                self.reply(bus, pending, &message.args)
            }
            Some(Kind::Signal) => self.signal(bus, message),
            _ => Ok(false),
        }
    }

    fn failed(&mut self, bus: &mut Bus, pending: Pending, message: &Message) -> bool {
        match pending {
            Pending::Root => {
                let changed = self.present;
                *self = Self {
                    full: self.full,
                    error: (message.error_name == "org.freedesktop.DBus.Error.ServiceUnknown")
                        .then(|| "NetworkManager is not running".into()),
                    ..Self::default()
                };
                changed || self.error.is_some()
            }
            Pending::Activate(ssid) => {
                self.delete_created(bus);
                self.activity = Activity::Failed {
                    ssid,
                    message: error_of(message).to_string(),
                    needs_password: false,
                };
                true
            }
            Pending::Action(context) => {
                self.error = Some(format!("{context}: {}", error_of(message)));
                true
            }
            _ => false,
        }
    }

    fn reply(&mut self, bus: &mut Bus, pending: Pending, args: &[Value]) -> io::Result<bool> {
        let first = args.first();
        match pending {
            Pending::Root => {
                self.present = true;
                self.error = None;
                if let Some(properties) = first {
                    self.root_properties(bus, properties)?;
                }
            }
            Pending::Devices => {
                for device in first.map_or(&[][..], Value::items).iter().take(32) {
                    if let Some(path) = device.as_str() {
                        let serial = bus.get_all(SERVICE, path, DEVICE)?;
                        self.expect(serial, Pending::Device(path.into()));
                    }
                }
                return Ok(false);
            }
            Pending::Device(path) => {
                let properties = first.cloned().unwrap_or(Value::Struct(Vec::new()));
                if properties.get("DeviceType").and_then(Value::as_u32) != Some(DEVICE_TYPE_WIFI)
                    || self.device.is_some()
                {
                    return Ok(false);
                }
                self.device_state = properties.get("State").and_then(Value::as_u32).unwrap_or(0);
                self.interface = properties
                    .get("Interface")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into();
                let serial = bus.get_all(SERVICE, &path, WIRELESS)?;
                self.expect(serial, Pending::Wireless);
                self.device = Some(path);
                self.scan(bus)?;
            }
            Pending::Wireless => {
                if let Some(properties) = first {
                    self.wireless_properties(bus, properties)?;
                }
            }
            Pending::AccessPoint(path) => {
                let Some(properties) = first else {
                    return Ok(false);
                };
                if self.access_points.len() >= MAX_ACCESS_POINTS
                    && !self.access_points.contains_key(&path)
                {
                    return Ok(false);
                }
                let mut ap = AccessPoint {
                    ssid: Vec::new(),
                    strength: 0,
                    security: Security::Open,
                    frequency: 0,
                };
                update_access_point(&mut ap, properties);
                self.access_points.insert(path, ap);
            }
            Pending::Primary(path) => {
                if path != self.primary_path {
                    return Ok(false);
                }
                let properties = first.cloned().unwrap_or(Value::Struct(Vec::new()));
                let id = properties
                    .get("Id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let kind = properties
                    .get("Type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                self.primary = match kind {
                    "802-11-wireless" => {
                        if let Some(ap) = properties
                            .get("SpecificObject")
                            .and_then(Value::as_str)
                            .filter(|ap| *ap != "/")
                        {
                            let serial = bus.get(SERVICE, ap, ACCESS_POINT, "Ssid")?;
                            self.expect(serial, Pending::PrimarySsid(path));
                        }
                        Primary::Wifi(id.into())
                    }
                    "802-3-ethernet" => Primary::Wired,
                    _ => Primary::Other(id.into()),
                };
            }
            Pending::PrimarySsid(path) => {
                if path != self.primary_path {
                    return Ok(false);
                }
                if let Some(ssid) = first
                    .and_then(Value::as_bytes)
                    .filter(|ssid| !ssid.is_empty())
                {
                    self.primary = Primary::Wifi(ssid_text(&ssid));
                }
            }
            Pending::Connections => {
                for path in first.map_or(&[][..], Value::items).iter().take(MAX_SAVED) {
                    if let Some(path) = path.as_str() {
                        self.request_settings(bus, path)?;
                    }
                }
                return Ok(false);
            }
            Pending::Settings(path) => {
                let Some(settings) = first else {
                    return Ok(false);
                };
                let wireless = settings.get("802-11-wireless");
                if settings
                    .get("connection")
                    .and_then(|section| section.get("type"))
                    .and_then(Value::as_str)
                    != Some("802-11-wireless")
                {
                    return Ok(false);
                }
                let ssid = wireless
                    .and_then(|section| section.get("ssid"))
                    .and_then(Value::as_bytes)
                    .unwrap_or_default();
                self.saved.retain(|saved| saved.path != path);
                if self.saved.len() < MAX_SAVED {
                    self.saved.push(Saved { path, ssid });
                }
            }
            Pending::Activate(_) => {
                // AddAndActivateConnection returns the new profile first.
                if args.len() == 2
                    && let Some(path) = first.and_then(Value::as_str)
                {
                    self.created = Some(path.into());
                }
                return Ok(false);
            }
            Pending::Action(_) | Pending::Ignore => return Ok(false),
        }
        Ok(true)
    }

    fn request_settings(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        let serial = bus.call(SERVICE, path, CONNECTION, "GetSettings", &[])?;
        self.expect(serial, Pending::Settings(path.into()));
        Ok(())
    }

    fn root_properties(&mut self, bus: &mut Bus, properties: &Value) -> io::Result<()> {
        if let Some(enabled) = properties.get("WirelessEnabled").and_then(Value::as_bool) {
            self.wireless_enabled = Some(enabled);
        }
        if let Some(enabled) = properties
            .get("WirelessHardwareEnabled")
            .and_then(Value::as_bool)
        {
            self.hardware_enabled = enabled;
        }
        if let Some(path) = properties.get("PrimaryConnection").and_then(Value::as_str)
            && path != self.primary_path
        {
            self.primary_path = path.into();
            self.primary = Primary::None;
            if path != "/" {
                let serial = bus.get_all(SERVICE, path, ACTIVE)?;
                self.expect(serial, Pending::Primary(path.into()));
            }
        }
        Ok(())
    }

    fn wireless_properties(&mut self, bus: &mut Bus, properties: &Value) -> io::Result<()> {
        if let Some(active) = properties.get("ActiveAccessPoint").and_then(Value::as_str) {
            self.active_ap = active.into();
        }
        if let Some(list) = properties.get("AccessPoints") {
            let paths: Vec<&str> = list.items().iter().filter_map(Value::as_str).collect();
            self.access_points
                .retain(|path, _| paths.contains(&path.as_str()));
            for path in paths.into_iter().take(MAX_ACCESS_POINTS) {
                if !self.access_points.contains_key(path) {
                    self.request_access_point(bus, path)?;
                }
            }
        }
        Ok(())
    }

    fn request_access_point(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        let serial = bus.get_all(SERVICE, path, ACCESS_POINT)?;
        self.expect(serial, Pending::AccessPoint(path.into()));
        Ok(())
    }

    fn delete_created(&mut self, bus: &mut Bus) {
        if let Some(path) = self.created.take() {
            let _ = bus.call_no_reply(SERVICE, &path, CONNECTION, "Delete", &[]);
        }
    }

    fn signal(&mut self, bus: &mut Bus, message: &Message) -> io::Result<bool> {
        if message.is_signal(DBUS, "NameOwnerChanged") {
            let owner = message
                .args
                .get(2)
                .and_then(Value::as_str)
                .unwrap_or_default();
            if message.args.first().and_then(Value::as_str) != Some(SERVICE) {
                return Ok(false);
            }
            let full = self.full;
            *self = Self {
                full,
                ..Self::default()
            };
            if owner.is_empty() {
                self.error = Some("NetworkManager is not running".into());
            } else {
                self.refresh(bus)?;
            }
            return Ok(true);
        }
        let path = message.path.as_str();
        if message.is_signal(PROPERTIES, "PropertiesChanged") {
            let interface = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(changed) = message.args.get(1) else {
                return Ok(false);
            };
            match interface {
                SERVICE if path == ROOT => self.root_properties(bus, changed)?,
                WIRELESS if Some(path) == self.device.as_deref() => {
                    self.wireless_properties(bus, changed)?
                }
                DEVICE if Some(path) == self.device.as_deref() => {
                    if let Some(state) = changed.get("State").and_then(Value::as_u32) {
                        self.device_state = state;
                    }
                }
                ACCESS_POINT => match self.access_points.get_mut(path) {
                    Some(ap) => {
                        let before = ap.clone();
                        update_access_point(ap, changed);
                        return Ok(*ap != before);
                    }
                    None => return Ok(false),
                },
                _ => return Ok(false),
            }
            return Ok(true);
        }
        if message.interface == WIRELESS && Some(path) == self.device.as_deref() {
            let ap = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            match message.member.as_str() {
                "AccessPointAdded" if !self.access_points.contains_key(ap) => {
                    self.request_access_point(bus, ap)?;
                    return Ok(false);
                }
                "AccessPointRemoved" => return Ok(self.access_points.remove(ap).is_some()),
                _ => return Ok(false),
            }
        }
        if message.is_signal(DEVICE, "StateChanged") && Some(path) == self.device.as_deref() {
            let state = message.args.first().and_then(Value::as_u32).unwrap_or(0);
            let reason = message.args.get(2).and_then(Value::as_u32).unwrap_or(0);
            self.device_state = state;
            if let Activity::Connecting(ssid) = &self.activity {
                if state == STATE_ACTIVATED {
                    self.created = None;
                    self.activity = Activity::Idle;
                } else if state == STATE_FAILED
                    || (state == STATE_DISCONNECTED && reason != 0 && reason != 39)
                {
                    let ssid = ssid.clone();
                    self.delete_created(bus);
                    let needs_password = matches!(reason, 7..=9);
                    self.activity = Activity::Failed {
                        ssid,
                        message: failure_text(reason).into(),
                        needs_password,
                    };
                }
            }
            return Ok(true);
        }
        if message.interface == SETTINGS {
            let connection = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            match message.member.as_str() {
                "NewConnection" => self.request_settings(bus, connection)?,
                "ConnectionRemoved" => {
                    let before = self.saved.len();
                    self.saved.retain(|saved| saved.path != connection);
                    return Ok(self.saved.len() != before);
                }
                _ => {}
            }
        }
        Ok(false)
    }
}

fn update_access_point(ap: &mut AccessPoint, properties: &Value) {
    if let Some(ssid) = properties.get("Ssid").and_then(Value::as_bytes) {
        ap.ssid = ssid.into_iter().take(32).collect();
    }
    if let Some(strength) = properties.get("Strength").and_then(Value::as_u32) {
        ap.strength = strength.min(100) as u8;
    }
    if let Some(frequency) = properties.get("Frequency").and_then(Value::as_u32) {
        ap.frequency = frequency;
    }
    let flags = properties.get("Flags").and_then(Value::as_u32);
    let wpa = properties.get("WpaFlags").and_then(Value::as_u32);
    let rsn = properties.get("RsnFlags").and_then(Value::as_u32);
    if flags.is_some() || wpa.is_some() || rsn.is_some() {
        ap.security = security(flags.unwrap_or(0), wpa.unwrap_or(0), rsn.unwrap_or(0));
    }
}

/// Classifies `NM80211ApFlags` and the WPA/RSN `NM80211ApSecurityFlags`.
fn security(flags: u32, wpa: u32, rsn: u32) -> Security {
    const KEY_MGMT_PSK: u32 = 0x100;
    const KEY_MGMT_802_1X: u32 = 0x200;
    const KEY_MGMT_SAE: u32 = 0x400;
    const KEY_MGMT_EAP_SUITE_B: u32 = 0x2000;
    let all = wpa | rsn;
    if all & (KEY_MGMT_802_1X | KEY_MGMT_EAP_SUITE_B) != 0 {
        Security::Enterprise
    } else if all & KEY_MGMT_PSK != 0 {
        Security::Psk
    } else if all & KEY_MGMT_SAE != 0 {
        Security::Sae
    } else if flags & 1 != 0 && all == 0 {
        Security::Wep
    } else {
        Security::Open
    }
}

/// `NMDeviceStateReason` in words.
fn failure_text(reason: u32) -> &'static str {
    match reason {
        7..=9 => "The password was not accepted",
        10 | 11 => "The network did not respond",
        5 | 6 | 15..=17 => "Could not get an address from the network",
        53 => "The network is out of range",
        _ => "Could not join the network",
    }
}

fn ssid_text(ssid: &[u8]) -> String {
    String::from_utf8_lossy(ssid).chars().take(32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ap(ssid: &str, strength: u8, frequency: u32, rsn: u32) -> AccessPoint {
        AccessPoint {
            ssid: ssid.as_bytes().to_vec(),
            strength,
            security: security(if rsn == 0 { 0 } else { 1 }, 0, rsn),
            frequency,
        }
    }

    #[test]
    fn networks_merge_access_points_and_lead_with_the_connection() {
        let mut nm = NetworkManager::full();
        nm.access_points
            .insert("/ap/1".into(), ap("Office", 40, 2412, 0x108));
        nm.access_points
            .insert("/ap/2".into(), ap("Office", 81, 5180, 0x108));
        nm.access_points
            .insert("/ap/3".into(), ap("Café", 90, 2437, 0));
        nm.access_points
            .insert("/ap/4".into(), ap("Home", 20, 5955, 0x400));
        nm.access_points
            .insert("/ap/5".into(), ap("", 99, 2412, 0x108));
        nm.saved.push(Saved {
            path: "/s/1".into(),
            ssid: b"Home".to_vec(),
        });
        nm.active_ap = "/ap/4".into();
        nm.device_state = STATE_ACTIVATED;
        let networks = nm.networks();
        let names: Vec<_> = networks.iter().map(|n| n.ssid.as_str()).collect();
        assert_eq!(names, ["Home", "Café", "Office"]);
        assert!(networks[0].active && networks[0].saved);
        assert_eq!(networks[0].security, Security::Sae);
        assert_eq!(networks[0].band(), "6 GHz");
        assert_eq!(networks[1].security, Security::Open);
        assert_eq!(networks[2].strength, 81);
        assert_eq!(networks[2].band(), "5 GHz");
        assert_eq!(networks[2].bars(), 4);
        assert_eq!(nm.connected_ssid().as_deref(), Some("Home"));
    }

    #[test]
    fn classifies_security_flags() {
        assert_eq!(security(0, 0, 0), Security::Open);
        assert_eq!(security(1, 0, 0), Security::Wep);
        assert_eq!(security(1, 0x108, 0x108), Security::Psk);
        assert_eq!(security(1, 0, 0x500), Security::Psk);
        assert_eq!(security(1, 0, 0x400), Security::Sae);
        assert_eq!(security(1, 0, 0x200), Security::Enterprise);
    }

    #[test]
    fn builds_profiles_for_each_kind_of_network() {
        let section = |sections: &Sections, name: &str| {
            sections
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        };
        let open = connection_settings("Cafe", false, Security::Open, &Secret::None)
            .unwrap()
            .unwrap();
        assert!(section(&open, "802-11-wireless-security").is_none());
        assert_eq!(
            connection_settings("Home", false, Security::Psk, &Secret::None).unwrap(),
            Err(Join::NeedsPassword)
        );
        assert!(
            connection_settings("Home", false, Security::Psk, &Secret::Password("short")).is_err()
        );
        let sae = connection_settings(
            "Home",
            true,
            Security::Sae,
            &Secret::Password("long enough"),
        )
        .unwrap()
        .unwrap();
        let security = section(&sae, "802-11-wireless-security").unwrap();
        assert_eq!(
            security.get("key-mgmt").and_then(Value::as_str),
            Some("sae")
        );
        let wireless = section(&sae, "802-11-wireless").unwrap();
        assert_eq!(wireless.get("hidden").and_then(Value::as_bool), Some(true));
        assert_eq!(
            connection_settings("Work", false, Security::Enterprise, &Secret::Password("x"))
                .unwrap(),
            Err(Join::NeedsSignIn)
        );
        let sign_in = SignIn {
            method: EapMethod::Ttls,
            identity: "ada@example.org",
            password: "secret",
            domain: "radius.example.org",
        };
        let work = connection_settings(
            "Work",
            false,
            Security::Enterprise,
            &Secret::Enterprise(sign_in),
        )
        .unwrap()
        .unwrap();
        let eap = section(&work, "802-1x").unwrap();
        assert_eq!(
            eap.get("identity").and_then(Value::as_str),
            Some("ada@example.org")
        );
        assert_eq!(
            eap.get("phase2-auth").and_then(Value::as_str),
            Some("mschapv2")
        );
        assert_eq!(
            eap.get("domain-suffix-match").and_then(Value::as_str),
            Some("radius.example.org")
        );
        assert_eq!(eap.get("eap").map(|v| v.items().len()), Some(1));
        let unchecked = SignIn {
            domain: " ",
            ..sign_in
        };
        let work = connection_settings(
            "Work",
            false,
            Security::Enterprise,
            &Secret::Enterprise(unchecked),
        )
        .unwrap()
        .unwrap();
        assert!(
            section(&work, "802-1x")
                .unwrap()
                .get("system-ca-certs")
                .is_none()
        );
    }

    #[test]
    fn device_failure_asks_for_a_password_again() {
        let mut nm = NetworkManager::full();
        nm.device = Some("/dev/1".into());
        nm.activity = Activity::Connecting("Home".into());
        let message = Message {
            kind: Some(Kind::Signal),
            path: "/dev/1".into(),
            interface: DEVICE.into(),
            member: "StateChanged".into(),
            args: vec![Value::U32(120), Value::U32(50), Value::U32(7)],
            ..Message::default()
        };
        // The bus is not touched when no profile was created.
        let (a, _b) = crystal_sys::net::UnixStream::pair().unwrap();
        let mut bus = Bus::for_test(a);
        assert!(nm.handle(&mut bus, &message).unwrap());
        assert_eq!(
            nm.activity,
            Activity::Failed {
                ssid: "Home".into(),
                message: "The password was not accepted".into(),
                needs_password: true,
            }
        );
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Reads the live NetworkManager state without changing it (a scan
    /// request is the only call with an effect).
    #[test]
    #[ignore = "requires NetworkManager on the system bus"]
    fn live_networks_are_listed() {
        let mut bus = Bus::open(super::super::BusKind::System).unwrap();
        let mut nm = NetworkManager::full();
        nm.start(&mut bus).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            let mut fds = [crystal_sys::poll::PollFd::readable(
                crystal_sys::fd::AsFd::as_fd(&bus),
            )];
            if crystal_sys::poll::wait(&mut fds, Some(std::time::Duration::from_millis(200)))
                .unwrap()
                == 0
            {
                continue;
            }
            for message in bus.receive().unwrap() {
                nm.handle(&mut bus, &message).unwrap();
            }
        }
        eprintln!(
            "enabled={:?} hw={} primary={:?} state={} ssid={:?} known={} error={:?}",
            nm.wireless_enabled,
            nm.hardware_enabled,
            nm.primary,
            nm.device_state,
            nm.connected_ssid(),
            nm.known_networks(),
            nm.error
        );
        for network in nm.networks() {
            eprintln!("  {network:?}");
        }
        assert!(nm.present);
    }
}
