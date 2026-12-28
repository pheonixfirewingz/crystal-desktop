//! NetworkManager over the system bus: the Wi-Fi radio, the primary
//! connection, VPN profiles, the Wi-Fi hotspot, and (for Refract's Wi-Fi
//! page) access points, saved profiles, joining, and forgetting.
//!
//! [`NetworkManager`] is a state machine over a shared [`Bus`]: the owner
//! feeds it every received message and redraws when `handle` reports a
//! change. The light mode the shell uses subscribes only to the manager
//! object, active connections' state changes, and profile additions and
//! removals, so access-point strength updates never wake it.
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
const MAX_VPNS: usize = 32;
const MAX_ACTIVE: usize = 32;
const MAX_PENDING: usize = 256;
/// Wi-Fi adapters followed at once.
const MAX_WIFI_DEVICES: usize = 8;
/// `NM_DEVICE_TYPE_WIFI`.
const DEVICE_TYPE_WIFI: u32 = 2;
const STATE_ACTIVATED: u32 = 100;
const STATE_FAILED: u32 = 120;
const STATE_DISCONNECTED: u32 = 30;
/// `NMActiveConnectionState`.
const ACTIVE_ACTIVATING: u32 = 1;
const ACTIVE_ACTIVATED: u32 = 2;
const ACTIVE_DEACTIVATED: u32 = 4;
/// `NMActiveConnectionStateReason`: the VPN asked for a password nobody
/// gave, or rejected the one it got.
const REASON_NO_SECRETS: u32 = 9;
const REASON_LOGIN_FAILED: u32 = 10;
/// Connection types that can bring internet without Wi-Fi.
const UPLINKS: [&str; 8] = [
    "802-3-ethernet",
    "gsm",
    "cdma",
    "bluetooth",
    "pppoe",
    "adsl",
    "infiniband",
    "vlan",
];
/// The name the hotspot profile is saved under.
pub const HOTSPOT_ID: &str = "Hotspot";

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

/// Whether a VPN or the hotspot is up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkState {
    #[default]
    Off,
    Connecting,
    On,
}

/// A saved VPN profile: WireGuard, or a NetworkManager VPN plugin
/// (OpenVPN, OpenConnect, L2TP, and others).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vpn {
    /// The profile's settings object.
    pub path: String,
    pub id: String,
    /// `wireguard`, or the plugin's service type
    /// (`org.freedesktop.NetworkManager.openvpn`).
    pub service: String,
    pub state: LinkState,
}

impl Vpn {
    /// The protocol in words.
    pub fn kind(&self) -> String {
        vpn_kind(&self.service)
    }

    /// A plugin VPN that asks for a user name and password.
    pub fn plugin(&self) -> bool {
        self.service != "wireguard"
    }
}

/// The protocol of a VPN service type in words.
pub fn vpn_kind(service: &str) -> String {
    let name = service.rsplit('.').next().unwrap_or(service);
    match name {
        "wireguard" => "WireGuard".into(),
        "openvpn" => "OpenVPN".into(),
        "openconnect" => "OpenConnect".into(),
        "vpnc" => "Cisco IPsec".into(),
        "strongswan" | "libreswan" => "IPsec".into(),
        "l2tp" => "L2TP".into(),
        "pptp" => "PPTP".into(),
        "fortisslvpn" => "Fortinet SSL".into(),
        "sstp" => "SSTP".into(),
        "" => "VPN".into(),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// A VPN that stopped because it needs a user name and password, or
/// failed otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VpnFailure {
    pub path: String,
    pub id: String,
    pub message: String,
    pub needs_sign_in: bool,
}

/// The Wi-Fi hotspot profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hotspot {
    pub path: String,
    pub ssid: String,
    /// Read back from NetworkManager in the full view only.
    pub password: Option<String>,
    pub state: LinkState,
}

/// Why the hotspot cannot be turned on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotspotBlocker {
    WifiOff,
    /// The internet comes over Wi-Fi. NetworkManager would give the adapter
    /// to the hotspot and leave it nothing to share.
    WifiIsUplink,
    /// Nothing brings internet, so there is nothing to share.
    NoUplink,
    /// NetworkManager has not said yet what brings the internet.
    Checking,
}

/// Where the internet comes from, as far as the hotspot cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Uplink {
    Unknown,
    None,
    Wifi,
    Shareable,
}

impl HotspotBlocker {
    pub fn message(self) -> &'static str {
        match self {
            Self::WifiOff => "Turn on Wi-Fi to use the hotspot.",
            Self::WifiIsUplink => {
                "This computer's internet comes over Wi-Fi, which the hotspot would turn off. Connect a network cable or a mobile modem first."
            }
            Self::NoUplink => {
                "There is no internet to share. Connect a network cable or a mobile modem first."
            }
            Self::Checking => "Checking the internet connection…",
        }
    }

    /// For a Quick Settings tile.
    pub fn short(self) -> &'static str {
        match self {
            Self::WifiOff => "Wi-Fi is off",
            Self::WifiIsUplink => "Needs a cable or modem",
            Self::NoUplink => "No internet to share",
            Self::Checking => "Checking…",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Active {
    path: String,
    /// The profile it runs.
    profile: String,
    /// Its connection type (`802-11-wireless`).
    kind: String,
    state: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AccessPoint {
    ssid: Vec<u8>,
    strength: u8,
    security: Security,
    frequency: u32,
    /// The Wi-Fi device that sees it.
    device: String,
}

/// One Wi-Fi adapter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WifiDevice {
    path: String,
    state: u32,
    interface: String,
    active_ap: String,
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
    /// must chain to a system CA and match it.
    pub domain: &'a str,
    /// The user chose, visibly, not to check the server's certificate. With
    /// no domain and without this choice no profile is made: an unchecked
    /// tunnel hands the password exchange to any access point that copies
    /// the network's name.
    pub unchecked: bool,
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
            } else if !sign_in.unchecked {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Enter the server's domain so its certificate can be checked",
                ));
            }
            sections.push((
                "802-11-wireless-security",
                Value::properties([("key-mgmt", Value::str("wpa-eap"))]),
            ));
            sections.push(("802-1x", Value::properties(eap)));
        }
        (Security::Enterprise, _) => return Ok(Err(Join::NeedsSignIn)),
        (_, Secret::Password(password)) => {
            check_password(password)?;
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

/// A WPA passphrase has 8 to 63 characters; 64 characters are the raw
/// key, which must be hexadecimal.
fn check_password(password: &str) -> io::Result<()> {
    let raw_key = password.len() == 64 && password.bytes().all(|b| b.is_ascii_hexdigit());
    if (8..=63).contains(&password.len()) || raw_key {
        return Ok(());
    }
    let message = if password.len() == 64 {
        "A 64-character Wi-Fi key uses only 0–9 and a–f"
    } else {
        "Wi-Fi passwords have 8 to 63 characters"
    };
    Err(io::Error::new(io::ErrorKind::InvalidInput, message))
}

/// `settings` (as read with `GetSettings`) with the Wi-Fi password set to
/// `password` and everything else kept: `Update` replaces the whole
/// profile, so the rest is sent back as it was. A profile saved without
/// security gets `key_mgmt` with the password.
pub fn with_password(settings: &Value, password: &str, key_mgmt: &str) -> io::Result<Value> {
    check_password(password)?;
    let Value::Dict {
        key,
        value,
        entries,
    } = settings
    else {
        return Err(io::Error::other("The saved network could not be read"));
    };
    let mut entries = entries.clone();
    let psk = (Value::str("psk"), Value::variant(Value::str(password)));
    match entries
        .iter_mut()
        .find(|(name, _)| name.as_str() == Some("802-11-wireless-security"))
    {
        Some((_, Value::Dict { entries: old, .. })) => {
            old.retain(|(name, _)| name.as_str() != Some("psk"));
            old.push(psk);
        }
        _ => {
            entries.retain(|(name, _)| name.as_str() != Some("802-11-wireless-security"));
            entries.push((
                Value::str("802-11-wireless-security"),
                Value::properties([
                    ("key-mgmt", Value::str(key_mgmt)),
                    ("psk", Value::str(password)),
                ]),
            ));
        }
    }
    Ok(Value::Dict {
        key: key.clone(),
        value: value.clone(),
        entries,
    })
}

/// The settings of the hotspot profile: WPA2 personal with CCMP, which
/// every phone joins, on 2.4 GHz, which every adapter can serve, sharing
/// the other connection through NetworkManager's NAT and DHCP.
pub fn hotspot_settings(ssid: &str, password: &str) -> io::Result<Sections> {
    if ssid.trim().is_empty() || ssid.len() > 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Hotspot names have 1 to 32 bytes",
        ));
    }
    if !(8..=63).contains(&password.len()) || !password.is_ascii() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Hotspot passwords have 8 to 63 ASCII characters",
        ));
    }
    let strings = |items: &[&str]| Value::Array {
        item: "s".into(),
        items: items.iter().map(|item| Value::str(*item)).collect(),
    };
    Ok(vec![
        (
            "connection",
            Value::properties([
                ("id", Value::str(HOTSPOT_ID)),
                ("type", Value::str("802-11-wireless")),
                ("autoconnect", Value::Bool(false)),
            ]),
        ),
        (
            "802-11-wireless",
            Value::properties([
                ("ssid", Value::bytes(ssid.as_bytes())),
                ("mode", Value::str("ap")),
                ("band", Value::str("bg")),
            ]),
        ),
        (
            "802-11-wireless-security",
            Value::properties([
                ("key-mgmt", Value::str("wpa-psk")),
                ("psk", Value::str(password)),
                ("proto", strings(&["rsn"])),
                ("pairwise", strings(&["ccmp"])),
                ("group", strings(&["ccmp"])),
            ]),
        ),
        (
            "ipv4",
            Value::properties([("method", Value::str("shared"))]),
        ),
        (
            "ipv6",
            Value::properties([("method", Value::str("ignore"))]),
        ),
    ])
}

/// `settings` (as read with `GetSettings`) with the hotspot's name and
/// password changed and the rest kept. `Update` replaces the whole profile.
pub fn with_hotspot(settings: &Value, ssid: &str, password: &str) -> io::Result<Value> {
    let Value::Dict {
        key,
        value,
        entries,
    } = settings
    else {
        return Err(io::Error::other("The hotspot could not be read"));
    };
    let mut entries = entries.clone();
    for (name, section) in hotspot_settings(ssid, password)? {
        if !matches!(name, "802-11-wireless" | "802-11-wireless-security") {
            continue;
        }
        let Value::Dict { entries: new, .. } = &section else {
            continue;
        };
        match entries
            .iter_mut()
            .find(|(key, _)| key.as_str() == Some(name))
        {
            Some((_, Value::Dict { entries: old, .. })) => {
                for (key, value) in new {
                    // The band is the profile's own business.
                    if key.as_str() == Some("band") {
                        continue;
                    }
                    old.retain(|(name, _)| name.as_str() != key.as_str());
                    old.push((key.clone(), value.clone()));
                }
            }
            _ => entries.push((Value::str(name), section)),
        }
    }
    Ok(Value::Dict {
        key: key.clone(),
        value: value.clone(),
        entries,
    })
}

/// A random hotspot password: twelve letters and digits without the ones
/// that are easy to mistake (0/O, 1/l/I).
pub fn hotspot_password() -> io::Result<String> {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut bytes = [0u8; 12];
    crystal_sys::random::fill(&mut bytes)?;
    // 256 is not a multiple of the alphabet, so redraw the few bytes
    // that would bias the choice.
    let limit = 256 - 256 % ALPHABET.len();
    let mut password = String::with_capacity(bytes.len());
    for mut byte in bytes {
        while usize::from(byte) >= limit {
            let mut one = [0u8; 1];
            crystal_sys::random::fill(&mut one)?;
            byte = one[0];
        }
        password.push(char::from(ALPHABET[usize::from(byte) % ALPHABET.len()]));
    }
    Ok(password)
}

/// The `vpn.data` and `vpn.secrets` keys of a plugin's user name and
/// password.
fn sign_in_keys(service: &str) -> (&'static str, &'static str) {
    match service.rsplit('.').next().unwrap_or_default() {
        "l2tp" | "pptp" | "sstp" => ("user", "password"),
        "vpnc" => ("Xauth username", "Xauth password"),
        _ => ("username", "password"),
    }
}

/// Saves a user name and password into a plugin VPN profile's settings
/// (as read with `GetSettings`): the password is kept by NetworkManager
/// (`password-flags` 0) so the VPN connects again without asking. `stored`
/// is what `GetSecrets` returned: `Update` drops the secrets it leaves out.
pub fn with_vpn_sign_in(
    settings: &Value,
    stored: Option<&Value>,
    user: &str,
    password: &str,
) -> io::Result<Value> {
    let Value::Dict {
        key,
        value,
        entries,
    } = settings
    else {
        return Err(io::Error::other("The VPN profile could not be read"));
    };
    let mut entries = entries.clone();
    let vpn = entries
        .iter_mut()
        .find(|(name, _)| name.as_str() == Some("vpn"))
        .map(|(_, section)| section)
        .ok_or_else(|| io::Error::other("This profile is not a VPN"))?;
    let service = vpn
        .get("service-type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (user_key, password_key) = sign_in_keys(&service);
    let flags_key = format!("{password_key}-flags");
    let Value::Dict {
        entries: fields, ..
    } = vpn
    else {
        return Err(io::Error::other("The VPN profile could not be read"));
    };
    let mut data = fields
        .iter()
        .find(|(name, _)| name.as_str() == Some("data"))
        .and_then(|(_, data)| string_map(data.unvariant()))
        .unwrap_or_default();
    if !user.is_empty() {
        data.insert(user_key.to_owned(), user.to_owned());
    }
    data.insert(flags_key, "0".into());
    let mut secrets = stored
        .and_then(|stored| stored.get("vpn"))
        .and_then(|section| section.get("secrets"))
        .and_then(string_map)
        .unwrap_or_default();
    secrets.insert(password_key.to_owned(), password.to_owned());
    fields.retain(|(name, _)| !matches!(name.as_str(), Some("data" | "secrets")));
    fields.push((Value::str("data"), Value::variant(string_dict(data))));
    fields.push((Value::str("secrets"), Value::variant(string_dict(secrets))));
    Ok(Value::Dict {
        key: key.clone(),
        value: value.clone(),
        entries,
    })
}

fn string_map(value: &Value) -> Option<BTreeMap<String, String>> {
    let Value::Dict { entries, .. } = value else {
        return None;
    };
    Some(
        entries
            .iter()
            .filter_map(|(key, value)| {
                Some((
                    key.as_str()?.to_owned(),
                    value.unvariant().as_str()?.to_owned(),
                ))
            })
            .collect(),
    )
}

fn string_dict(map: BTreeMap<String, String>) -> Value {
    Value::Dict {
        key: "s".into(),
        value: "s".into(),
        entries: map
            .into_iter()
            .map(|(key, value)| (Value::Str(key), Value::Str(value)))
            .collect(),
    }
}

#[derive(Clone, Debug)]
enum Pending {
    Root,
    Devices,
    Device(String),
    /// A Wi-Fi device's wireless properties.
    Wireless(String),
    /// An access point, and the device that reported it.
    AccessPoint(String, String),
    /// A saved profile's settings, read to change its password in place
    /// and then connect.
    UpdatePassword {
        path: String,
        ssid: String,
        password: String,
        /// For a profile saved without security.
        key_mgmt: &'static str,
        device: String,
        specific: String,
    },
    /// The profile was saved with the new password: connect.
    PasswordSaved {
        path: String,
        ssid: String,
        device: String,
        specific: String,
    },
    Primary(String),
    PrimarySsid(String),
    Connections,
    Settings(String),
    Activate(String),
    Action(&'static str),
    /// An active connection's profile and state.
    ActiveConnection(String),
    /// Bringing up a VPN or the hotspot (by profile path).
    Link(String),
    /// A plugin VPN's settings, read to save a sign-in into them.
    SignIn {
        path: String,
        user: String,
        password: String,
    },
    /// Its stored secrets, read to keep them.
    SignInSecrets {
        path: String,
        settings: Value,
        user: String,
        password: String,
    },
    /// Saved after a sign-in: connect.
    Connect(String),
    HotspotSecrets(String),
    /// A new hotspot profile, brought up when `activate`.
    AddHotspot {
        activate: bool,
    },
    /// The hotspot's settings, read to change its name and password.
    EditHotspot {
        path: String,
        name: String,
        password: String,
    },
    /// Saved with a new name and password.
    HotspotSaved {
        path: String,
        name: String,
        password: String,
    },
    Ignore,
}

impl Pending {
    /// A read of state that a later signal or refresh reads again.
    fn is_refreshable_read(&self) -> bool {
        matches!(
            self,
            Self::Devices
                | Self::Device(_)
                | Self::Wireless(_)
                | Self::AccessPoint(..)
                | Self::Primary(_)
                | Self::PrimarySsid(_)
                | Self::ActiveConnection(_)
        )
    }
}

#[derive(Default)]
pub struct NetworkManager {
    full: bool,
    /// Reads the hotspot's password back (Refract's Network page).
    secrets: bool,
    /// NetworkManager answered on the bus.
    pub present: bool,
    pub wireless_enabled: Option<bool>,
    pub hardware_enabled: bool,
    pub primary: Primary,
    primary_path: String,
    /// The primary connection's type.
    primary_kind: String,
    /// Every Wi-Fi adapter. `device`, `device_state`, `interface` and
    /// `active_ap` mirror the current one: the connected one, else the
    /// first ([`Self::sync_current`]).
    devices: Vec<WifiDevice>,
    device: Option<String>,
    pub device_state: u32,
    pub interface: String,
    active_ap: String,
    /// The device a join runs on, whose state ends it.
    join_device: Option<String>,
    access_points: BTreeMap<String, AccessPoint>,
    saved: Vec<Saved>,
    pending: Vec<(u32, Pending)>,
    pub activity: Activity,
    /// A profile created for the current attempt, deleted if it fails so a
    /// mistyped password is never saved.
    created: Option<String>,
    pub error: Option<String>,
    vpns: Vec<Vpn>,
    hotspot: Option<Hotspot>,
    /// `ActiveConnections`, and what is known of each.
    active_paths: Vec<String>,
    active: Vec<Active>,
    /// A profile told to stop before its active connection was known.
    cancel: Option<String>,
    /// The hotspot's active connection stopped for want of an uplink.
    stranded: Option<String>,
    /// Why the hotspot did not start or change.
    pub hotspot_error: Option<String>,
    /// The last VPN that failed to connect, until taken.
    pub vpn_failure: Option<VpnFailure>,
}

impl std::fmt::Debug for NetworkManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkManager")
            .field("present", &self.present)
            .field("wireless_enabled", &self.wireless_enabled)
            .field("primary", &self.primary)
            .field("device_state", &self.device_state)
            .field("interface", &self.interface)
            .finish_non_exhaustive()
    }
}

impl NetworkManager {
    /// The shell's view: radio state and primary connection only.
    pub fn light() -> Self {
        Self::default()
    }

    /// Refract's Network page: the light view plus the hotspot's
    /// password, without scanning.
    pub fn network() -> Self {
        Self {
            secrets: true,
            ..Self::default()
        }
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
            // Adapters plugged in or out later (USB Wi-Fi).
            bus.add_match(&format!(
                "{sender},interface='{SERVICE}',member='DeviceAdded',path='{ROOT}'"
            ))?;
            bus.add_match(&format!(
                "{sender},interface='{SERVICE}',member='DeviceRemoved',path='{ROOT}'"
            ))?;
        } else {
            bus.add_match(&format!(
                "{sender},interface='{PROPERTIES}',member='PropertiesChanged',path='{ROOT}'"
            ))?;
        }
        // Profiles come and go, and connections change state, only when
        // someone acts, so both views follow them.
        bus.add_match(&format!("{sender},interface='{SETTINGS}'"))?;
        bus.add_match(&format!(
            "{sender},interface='{CONNECTION}',member='Updated'"
        ))?;
        bus.add_match(&format!(
            "{sender},interface='{ACTIVE}',member='StateChanged'"
        ))?;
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
        }
        let serial = bus.call(SERVICE, SETTINGS_PATH, SETTINGS, "ListConnections", &[])?;
        self.expect(serial, Pending::Connections);
        Ok(())
    }

    /// Waits for the reply to `serial`. When full, a property read gives
    /// way first (the next change reads it again); a user's action, a
    /// sign-in or the root lookup is dropped only if nothing else can be.
    fn expect(&mut self, serial: u32, pending: Pending) {
        if self.pending.len() >= MAX_PENDING {
            let evict = self
                .pending
                .iter()
                .position(|(_, p)| p.is_refreshable_read())
                .unwrap_or(0);
            self.pending.remove(evict);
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

    #[cfg(test)]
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
        let active: Vec<&[u8]> = self
            .devices
            .iter()
            .filter(|device| device.state == STATE_ACTIVATED)
            .filter_map(|device| self.access_points.get(&device.active_ap))
            .map(|ap| ap.ssid.as_slice())
            .collect();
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
                    active: active.contains(&ap.ssid.as_slice()),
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
        let paths: Vec<String> = self.devices.iter().map(|d| d.path.clone()).collect();
        for device in paths {
            self.scan_device(bus, &device)?;
        }
        Ok(())
    }

    fn scan_device(&mut self, bus: &mut Bus, device: &str) -> io::Result<()> {
        let serial = bus.call(
            SERVICE,
            device,
            WIRELESS,
            "RequestScan",
            &[Value::properties([])],
        )?;
        self.expect(serial, Pending::Ignore);
        Ok(())
    }

    /// Picks the device the other fields describe: the connected one,
    /// else the first.
    fn sync_current(&mut self) {
        let current = self
            .devices
            .iter()
            .find(|device| device.state == STATE_ACTIVATED)
            .or_else(|| self.devices.first())
            .cloned()
            .unwrap_or_default();
        self.device = (!current.path.is_empty()).then_some(current.path);
        self.device_state = current.state;
        self.interface = current.interface;
        self.active_ap = current.active_ap;
    }

    fn wifi_device(&mut self, path: &str) -> Option<&mut WifiDevice> {
        self.devices.iter_mut().find(|device| device.path == path)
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
        let current = self
            .device
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No Wi-Fi adapter"))?;
        let strongest = self
            .access_points
            .iter()
            .filter(|(_, ap)| ap.ssid == ssid.as_bytes())
            .max_by_key(|(_, ap)| ap.strength);
        // The adapter that sees the network best joins it.
        let device = strongest.map_or(current, |(_, ap)| ap.device.clone());
        let ap = strongest.map(|(path, ap)| (path.clone(), ap.security));
        self.join_device = Some(device.clone());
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
            if let Secret::Password(password) = secret {
                // Change the saved profile's password in place, keeping
                // its other settings, then connect.
                let serial = bus.call(SERVICE, &profile, CONNECTION, "GetSettings", &[])?;
                self.expect(
                    serial,
                    Pending::UpdatePassword {
                        path: profile,
                        ssid: ssid.into(),
                        password: password.into(),
                        key_mgmt: if security == Security::Sae {
                            "sae"
                        } else {
                            "wpa-psk"
                        },
                        device,
                        specific: ap.map_or_else(|| "/".to_owned(), |(path, _)| path),
                    },
                );
                self.activity = Activity::Connecting(ssid.into());
                return Ok(Join::Started);
            }
            // A new sign-in replaces the profile that holds the old one.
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

    /// Saved VPN profiles by name.
    pub fn vpns(&self) -> &[Vpn] {
        &self.vpns
    }

    /// The VPN that is up or coming up, if any.
    pub fn vpn_active(&self) -> Option<&Vpn> {
        self.vpns
            .iter()
            .filter(|vpn| vpn.state != LinkState::Off)
            .max_by_key(|vpn| vpn.state == LinkState::On)
    }

    pub fn hotspot(&self) -> Option<&Hotspot> {
        self.hotspot.as_ref()
    }

    /// Brings a VPN up or down by its profile path.
    pub fn set_vpn(&mut self, bus: &mut Bus, path: &str, on: bool) -> io::Result<()> {
        self.error = None;
        if on {
            self.vpn_failure = None;
            self.cancel = None;
            let serial = bus.call(
                SERVICE,
                ROOT,
                SERVICE,
                "ActivateConnection",
                &[Value::path(path), Value::path("/"), Value::path("/")],
            )?;
            self.expect(serial, Pending::Link(path.into()));
            self.set_link_state(path, LinkState::Connecting);
            return Ok(());
        }
        self.deactivate(bus, path)
    }

    fn deactivate(&mut self, bus: &mut Bus, profile: &str) -> io::Result<()> {
        let actives: Vec<String> = self
            .active
            .iter()
            .filter(|active| active.profile == profile)
            .map(|active| active.path.clone())
            .collect();
        if actives.is_empty() {
            // Still on its way up: stop it as soon as it has a path.
            self.cancel = Some(profile.into());
        }
        for active in actives {
            self.deactivate_path(bus, &active)?;
        }
        Ok(())
    }

    fn deactivate_path(&mut self, bus: &mut Bus, active: &str) -> io::Result<()> {
        let serial = bus.call(
            SERVICE,
            ROOT,
            SERVICE,
            "DeactivateConnection",
            &[Value::path(active)],
        )?;
        self.expect(serial, Pending::Action("Could not disconnect"));
        Ok(())
    }

    /// Deletes a VPN profile.
    pub fn remove_vpn(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        if !self.vpns.iter().any(|vpn| vpn.path == path) {
            return Ok(());
        }
        let serial = bus.call(SERVICE, path, CONNECTION, "Delete", &[])?;
        self.expect(serial, Pending::Action("Could not remove the VPN"));
        Ok(())
    }

    /// Saves a user name and password into a plugin VPN profile, then
    /// connects it.
    pub fn sign_in_vpn(
        &mut self,
        bus: &mut Bus,
        path: &str,
        user: &str,
        password: &str,
    ) -> io::Result<()> {
        self.error = None;
        self.vpn_failure = None;
        self.cancel = None;
        let serial = bus.call(SERVICE, path, CONNECTION, "GetSettings", &[])?;
        self.expect(
            serial,
            Pending::SignIn {
                path: path.into(),
                user: user.into(),
                password: password.into(),
            },
        );
        self.set_link_state(path, LinkState::Connecting);
        Ok(())
    }

    /// Why the hotspot cannot be turned on now.
    pub fn hotspot_blocker(&self) -> Option<HotspotBlocker> {
        if !self.enabled() {
            return Some(HotspotBlocker::WifiOff);
        }
        match self.uplink() {
            Uplink::Unknown => Some(HotspotBlocker::Checking),
            Uplink::None => Some(HotspotBlocker::NoUplink),
            Uplink::Wifi => Some(HotspotBlocker::WifiIsUplink),
            Uplink::Shareable => None,
        }
    }

    fn uplink(&self) -> Uplink {
        match &self.primary {
            _ if self.primary_path == "/" => Uplink::None,
            Primary::None => Uplink::Unknown,
            Primary::Wifi(_) => Uplink::Wifi,
            Primary::Wired => Uplink::Shareable,
            Primary::Other(_) if UPLINKS.contains(&self.primary_kind.as_str()) => Uplink::Shareable,
            // A tunnel or a bridge: what it runs over decides.
            Primary::Other(_) => {
                let hotspot = self.hotspot.as_ref().map(|hotspot| hotspot.path.as_str());
                if self.active.iter().any(|active| {
                    active.kind == "802-11-wireless"
                        && Some(active.profile.as_str()) != hotspot
                        && matches!(active.state, ACTIVE_ACTIVATING | ACTIVE_ACTIVATED)
                }) {
                    Uplink::Wifi
                } else if self
                    .active_paths
                    .iter()
                    .any(|path| !self.active.iter().any(|active| active.path == *path))
                {
                    Uplink::Unknown
                } else if self.active.iter().any(|active| {
                    UPLINKS.contains(&active.kind.as_str()) && active.state == ACTIVE_ACTIVATED
                }) {
                    Uplink::Shareable
                } else {
                    Uplink::None
                }
            }
        }
    }

    /// Stops a running hotspot that has lost the connection it shared, so
    /// NetworkManager can take Wi-Fi back to a known network. The shell
    /// calls this after each change. Asks once per activation.
    pub fn stop_stranded_hotspot(&mut self, bus: &mut Bus) -> io::Result<()> {
        if self.uplink() != Uplink::None {
            return Ok(());
        }
        let Some(hotspot) = &self.hotspot else {
            return Ok(());
        };
        let Some(active) = self
            .active
            .iter()
            .find(|active| {
                active.profile == hotspot.path
                    && matches!(active.state, ACTIVE_ACTIVATING | ACTIVE_ACTIVATED)
                    && self.stranded.as_ref() != Some(&active.path)
            })
            .map(|active| active.path.clone())
        else {
            return Ok(());
        };
        self.stranded = Some(active.clone());
        self.deactivate_path(bus, &active)
    }

    /// Every saved profile has been read.
    fn profiles_known(&self) -> bool {
        self.present
            && !self
                .pending
                .iter()
                .any(|(_, pending)| matches!(pending, Pending::Connections | Pending::Settings(_)))
    }

    /// The hotspot profile is being made.
    fn adding_hotspot(&self) -> bool {
        self.pending
            .iter()
            .any(|(_, pending)| matches!(pending, Pending::AddHotspot { .. }))
    }

    /// Turns the hotspot on or off. The first time, a profile named after
    /// `name` with a random password is made.
    pub fn set_hotspot(&mut self, bus: &mut Bus, on: bool, name: &str) -> io::Result<()> {
        self.error = None;
        self.hotspot_error = None;
        if !on {
            if let Some(path) = self.hotspot.as_ref().map(|hotspot| hotspot.path.clone()) {
                self.deactivate(bus, &path)?;
            }
            return Ok(());
        }
        if let Some(blocker) = self.hotspot_blocker() {
            return Err(io::Error::other(blocker.message()));
        }
        if let Some(path) = self.hotspot.as_ref().map(|hotspot| hotspot.path.clone()) {
            return self.activate_hotspot(bus, &path);
        }
        if self.adding_hotspot() {
            return Ok(());
        }
        let password = hotspot_password()?;
        self.add_hotspot(bus, name, &password, true)
    }

    /// Renames the hotspot or changes its password; a running hotspot
    /// restarts with them.
    pub fn configure_hotspot(
        &mut self,
        bus: &mut Bus,
        name: &str,
        password: &str,
    ) -> io::Result<()> {
        self.error = None;
        self.hotspot_error = None;
        hotspot_settings(name, password)?;
        let Some(path) = self.hotspot.as_ref().map(|hotspot| hotspot.path.clone()) else {
            return self.add_hotspot(bus, name, password, false);
        };
        let serial = bus.call(SERVICE, &path, CONNECTION, "GetSettings", &[])?;
        self.expect(
            serial,
            Pending::EditHotspot {
                path,
                name: name.into(),
                password: password.into(),
            },
        );
        Ok(())
    }

    fn add_hotspot(
        &mut self,
        bus: &mut Bus,
        name: &str,
        password: &str,
        activate: bool,
    ) -> io::Result<()> {
        // One hotspot profile: never add a second while the first may be
        // unknown or on its way.
        if self.adding_hotspot() || !self.profiles_known() {
            return Err(io::Error::other(
                "Saved connections are still being read. Try again in a moment.",
            ));
        }
        let sections = hotspot_settings(name, password)?;
        let serial = bus.call(
            SERVICE,
            SETTINGS_PATH,
            SETTINGS,
            "AddConnection",
            &[Value::settings(sections)],
        )?;
        self.expect(serial, Pending::AddHotspot { activate });
        Ok(())
    }

    fn activate_hotspot(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        self.cancel = None;
        let device = self.device.clone().unwrap_or_else(|| "/".into());
        let serial = bus.call(
            SERVICE,
            ROOT,
            SERVICE,
            "ActivateConnection",
            &[Value::path(path), Value::path(device), Value::path("/")],
        )?;
        self.expect(serial, Pending::Link(path.into()));
        self.set_link_state(path, LinkState::Connecting);
        Ok(())
    }

    fn set_link_state(&mut self, profile: &str, state: LinkState) {
        if let Some(vpn) = self.vpns.iter_mut().find(|vpn| vpn.path == profile) {
            vpn.state = state;
        }
        if let Some(hotspot) = self.hotspot.as_mut().filter(|h| h.path == profile) {
            hotspot.state = state;
        }
    }

    /// Recomputes each VPN's and the hotspot's state from the active
    /// connections.
    fn link_states(&mut self) {
        let state_of = |active: &[Active], profile: &str| {
            active
                .iter()
                .filter(|active| active.profile == profile)
                .map(|active| match active.state {
                    ACTIVE_ACTIVATED => LinkState::On,
                    ACTIVE_ACTIVATING => LinkState::Connecting,
                    _ => LinkState::Off,
                })
                .max_by_key(|state| match state {
                    LinkState::On => 2,
                    LinkState::Connecting => 1,
                    LinkState::Off => 0,
                })
                .unwrap_or(LinkState::Off)
        };
        for vpn in &mut self.vpns {
            vpn.state = state_of(&self.active, &vpn.path);
        }
        if let Some(hotspot) = &mut self.hotspot {
            hotspot.state = state_of(&self.active, &hotspot.path);
        }
    }

    fn active_state(&mut self, path: &str, state: u32, reason: Option<u32>) -> bool {
        let Some(active) = self.active.iter_mut().find(|active| active.path == path) else {
            return false;
        };
        if active.state == state {
            return false;
        }
        let was = active.state;
        active.state = state;
        let profile = active.profile.clone();
        // A VPN that never came up, and that nobody stopped.
        if state == ACTIVE_DEACTIVATED
            && was == ACTIVE_ACTIVATING
            && let Some(reason) = reason.filter(|reason| *reason > 2)
            && let Some(vpn) = self.vpns.iter().find(|vpn| vpn.path == profile)
        {
            let needs_sign_in =
                vpn.plugin() && matches!(reason, REASON_NO_SECRETS | REASON_LOGIN_FAILED);
            self.vpn_failure = Some(VpnFailure {
                path: vpn.path.clone(),
                id: vpn.id.clone(),
                message: vpn_failure_text(reason).into(),
                needs_sign_in,
            });
        }
        if state == ACTIVE_DEACTIVATED
            && was == ACTIVE_ACTIVATING
            && reason.is_some_and(|reason| reason > 2)
            && self.hotspot.as_ref().is_some_and(|h| h.path == profile)
        {
            self.hotspot_error = Some(
                "The hotspot could not start. The Wi-Fi adapter may not support one, or dnsmasq is not installed.".into(),
            );
        }
        self.link_states();
        true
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
                    secrets: self.secrets,
                    error: (message.error_name == "org.freedesktop.DBus.Error.ServiceUnknown")
                        .then(|| "NetworkManager is not running".into()),
                    ..Self::default()
                };
                changed || self.error.is_some()
            }
            Pending::UpdatePassword { ssid, .. } | Pending::PasswordSaved { ssid, .. } => {
                self.activity = Activity::Failed {
                    ssid,
                    message: format!("The new password could not be saved: {}", error_of(message)),
                    needs_password: false,
                };
                true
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
            Pending::SignInSecrets {
                path,
                settings,
                user,
                password,
            } => {
                // Nothing stored, or nothing this session may read.
                match self.save_sign_in(bus, path, &settings, None, &user, &password) {
                    Ok(changed) => changed,
                    Err(error) => {
                        self.error = Some(error.to_string());
                        true
                    }
                }
            }
            Pending::EditHotspot { .. } | Pending::HotspotSaved { .. } => {
                self.hotspot_error = Some(format!(
                    "Could not change the hotspot: {}",
                    error_of(message)
                ));
                true
            }
            Pending::Link(path) | Pending::SignIn { path, .. } | Pending::Connect(path) => {
                if self.cancel.as_ref() == Some(&path) {
                    self.cancel = None;
                }
                let id = self
                    .vpns
                    .iter()
                    .find(|vpn| vpn.path == path)
                    .map(|vpn| vpn.id.clone());
                self.set_link_state(&path, LinkState::Off);
                self.link_states();
                let error = error_of(message);
                match id {
                    Some(id) => {
                        let needs_sign_in = message.error_name.ends_with("NoSecrets");
                        self.vpn_failure = Some(VpnFailure {
                            path,
                            message: if needs_sign_in {
                                "It needs a user name and password".into()
                            } else {
                                error.to_string()
                            },
                            id,
                            needs_sign_in,
                        });
                    }
                    None => {
                        self.hotspot_error = Some(format!("Could not start the hotspot: {error}"));
                    }
                }
                true
            }
            Pending::AddHotspot { .. } => {
                self.hotspot_error =
                    Some(format!("Could not make the hotspot: {}", error_of(message)));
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
                    || self.devices.iter().any(|device| device.path == path)
                    || self.devices.len() >= MAX_WIFI_DEVICES
                {
                    return Ok(false);
                }
                self.devices.push(WifiDevice {
                    state: properties.get("State").and_then(Value::as_u32).unwrap_or(0),
                    interface: properties
                        .get("Interface")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    path: path.clone(),
                    active_ap: String::new(),
                });
                self.sync_current();
                let serial = bus.get_all(SERVICE, &path, WIRELESS)?;
                self.expect(serial, Pending::Wireless(path.clone()));
                self.scan_device(bus, &path)?;
            }
            Pending::Wireless(device) => {
                if let Some(properties) = first {
                    self.wireless_properties(bus, &device, properties)?;
                }
            }
            Pending::UpdatePassword {
                path,
                ssid,
                password,
                key_mgmt,
                device,
                specific,
            } => {
                let updated = first
                    .ok_or_else(|| io::Error::other("The saved network could not be read"))
                    .and_then(|settings| with_password(settings, &password, key_mgmt));
                match updated {
                    Ok(updated) => {
                        let serial = bus.call(SERVICE, &path, CONNECTION, "Update", &[updated])?;
                        self.expect(
                            serial,
                            Pending::PasswordSaved {
                                path,
                                ssid,
                                device,
                                specific,
                            },
                        );
                        return Ok(false);
                    }
                    Err(error) => {
                        self.activity = Activity::Failed {
                            ssid,
                            message: error.to_string(),
                            needs_password: false,
                        };
                    }
                }
            }
            Pending::PasswordSaved {
                path,
                ssid,
                device,
                specific,
            } => {
                let serial = bus.call(
                    SERVICE,
                    ROOT,
                    SERVICE,
                    "ActivateConnection",
                    &[
                        Value::path(path),
                        Value::path(device),
                        Value::path(specific),
                    ],
                )?;
                self.expect(serial, Pending::Activate(ssid));
                return Ok(false);
            }
            Pending::AccessPoint(path, device) => {
                let Some(properties) = first else {
                    return Ok(false);
                };
                if self.access_points.len() >= MAX_ACCESS_POINTS
                    && !self.access_points.contains_key(&path)
                {
                    return Ok(false);
                }
                if !self.devices.iter().any(|known| known.path == device) {
                    return Ok(false);
                }
                let mut ap = AccessPoint {
                    ssid: Vec::new(),
                    strength: 0,
                    security: Security::Open,
                    frequency: 0,
                    device,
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
                self.primary_kind = kind.into();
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
                return self.profile(bus, path, settings);
            }
            Pending::ActiveConnection(path) => {
                let Some(properties) = first else {
                    return Ok(false);
                };
                if !self.active_paths_contain(&path) {
                    return Ok(false);
                }
                let profile = properties
                    .get("Connection")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let kind = properties
                    .get("Type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let state = properties.get("State").and_then(Value::as_u32).unwrap_or(0);
                if self.cancel.as_ref() == Some(&profile) {
                    self.cancel = None;
                    self.deactivate_path(bus, &path)?;
                }
                self.active.retain(|active| active.path != path);
                if self.active.len() < MAX_ACTIVE {
                    self.active.push(Active {
                        path,
                        profile,
                        kind,
                        state,
                    });
                }
                self.link_states();
            }
            Pending::SignIn {
                path,
                user,
                password,
            } => {
                let Some(settings) = first else {
                    return Ok(false);
                };
                let settings = settings.clone();
                let serial = bus.call(
                    SERVICE,
                    &path,
                    CONNECTION,
                    "GetSecrets",
                    &[Value::str("vpn")],
                )?;
                self.expect(
                    serial,
                    Pending::SignInSecrets {
                        path,
                        settings,
                        user,
                        password,
                    },
                );
                return Ok(false);
            }
            Pending::SignInSecrets {
                path,
                settings,
                user,
                password,
            } => {
                return self.save_sign_in(bus, path, &settings, first, &user, &password);
            }
            Pending::EditHotspot {
                path,
                name,
                password,
            } => {
                let updated = first
                    .ok_or_else(|| io::Error::other("The hotspot could not be read"))
                    .and_then(|settings| with_hotspot(settings, &name, &password));
                match updated {
                    Ok(updated) => {
                        let serial = bus.call(SERVICE, &path, CONNECTION, "Update", &[updated])?;
                        self.expect(
                            serial,
                            Pending::HotspotSaved {
                                path,
                                name,
                                password,
                            },
                        );
                        return Ok(false);
                    }
                    Err(error) => self.hotspot_error = Some(error.to_string()),
                }
            }
            Pending::HotspotSaved {
                path,
                name,
                password,
            } => {
                let Some(saved) = self.hotspot.as_mut().filter(|h| h.path == path) else {
                    return Ok(false);
                };
                saved.ssid = name;
                saved.password = Some(password);
                // A running hotspot restarts with them. It already has the
                // adapter, so nothing new is taken.
                if saved.state != LinkState::Off {
                    self.activate_hotspot(bus, &path)?;
                }
            }
            Pending::Connect(path) => {
                let serial = bus.call(
                    SERVICE,
                    ROOT,
                    SERVICE,
                    "ActivateConnection",
                    &[
                        Value::path(path.as_str()),
                        Value::path("/"),
                        Value::path("/"),
                    ],
                )?;
                self.expect(serial, Pending::Link(path));
                return Ok(false);
            }
            Pending::AddHotspot { activate } => {
                let Some(path) = first.and_then(Value::as_str).map(str::to_owned) else {
                    return Ok(false);
                };
                // `NewConnection` fills in the name; until then the path
                // is enough to bring it up.
                if self
                    .hotspot
                    .as_ref()
                    .is_none_or(|hotspot| hotspot.path != path)
                {
                    self.hotspot = Some(Hotspot {
                        path: path.clone(),
                        ..Hotspot::default()
                    });
                    self.request_settings(bus, &path)?;
                }
                if activate {
                    // The uplink may have gone while the profile was made.
                    match self.hotspot_blocker() {
                        Some(blocker) => self.hotspot_error = Some(blocker.message().into()),
                        None => self.activate_hotspot(bus, &path)?,
                    }
                }
            }
            Pending::HotspotSecrets(path) => {
                let psk = first
                    .and_then(|secrets| secrets.get("802-11-wireless-security"))
                    .and_then(|section| section.get("psk"))
                    .and_then(Value::as_str);
                match (&mut self.hotspot, psk) {
                    (Some(hotspot), Some(psk)) if hotspot.path == path => {
                        hotspot.password = Some(psk.into());
                    }
                    _ => return Ok(false),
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
            Pending::Link(profile) => {
                if self.cancel.as_ref() == Some(&profile)
                    && let Some(active) = first.and_then(Value::as_str)
                {
                    self.cancel = None;
                    self.deactivate_path(bus, active)?;
                }
                return Ok(false);
            }
            Pending::Action(_) | Pending::Ignore => return Ok(false),
        }
        Ok(true)
    }

    /// Saves a sign-in with the secrets the profile already had.
    fn save_sign_in(
        &mut self,
        bus: &mut Bus,
        path: String,
        settings: &Value,
        stored: Option<&Value>,
        user: &str,
        password: &str,
    ) -> io::Result<bool> {
        let updated = match with_vpn_sign_in(settings, stored, user, password) {
            Ok(updated) => updated,
            Err(error) => {
                self.set_link_state(&path, LinkState::Off);
                self.error = Some(error.to_string());
                return Ok(true);
            }
        };
        let serial = bus.call(SERVICE, &path, CONNECTION, "Update", &[updated])?;
        self.expect(serial, Pending::Connect(path));
        Ok(false)
    }

    fn active_paths_contain(&self, path: &str) -> bool {
        self.active_paths.iter().any(|active| active == path)
    }

    /// Sorts a saved profile into Wi-Fi networks, VPNs, or the hotspot.
    fn profile(&mut self, bus: &mut Bus, path: String, settings: &Value) -> io::Result<bool> {
        let connection = settings.get("connection");
        let text = |section: Option<&Value>, key: &str| {
            section
                .and_then(|section| section.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let kind = text(connection, "type");
        let id = text(connection, "id");
        let known_password = self
            .hotspot
            .as_ref()
            .filter(|hotspot| hotspot.path == path)
            .and_then(|hotspot| hotspot.password.clone());
        let had = self.forget_profile(&path);
        match kind.as_str() {
            "802-11-wireless" => {
                let wireless = settings.get("802-11-wireless");
                let ssid = wireless
                    .and_then(|section| section.get("ssid"))
                    .and_then(Value::as_bytes)
                    .unwrap_or_default();
                if text(wireless, "mode") == "ap" {
                    // One hotspot, and only the one made under its name:
                    // others are not Crystal's to change or stop.
                    if id != HOTSPOT_ID || self.hotspot.is_some() {
                        return Ok(had);
                    }
                    self.hotspot = Some(Hotspot {
                        path: path.clone(),
                        ssid: ssid_text(&ssid),
                        password: known_password,
                        state: LinkState::Off,
                    });
                    self.link_states();
                    if self.secrets {
                        let serial = bus.call(
                            SERVICE,
                            &path,
                            CONNECTION,
                            "GetSecrets",
                            &[Value::str("802-11-wireless-security")],
                        )?;
                        self.expect(serial, Pending::HotspotSecrets(path));
                    }
                    return Ok(true);
                }
                if !self.full {
                    return Ok(had);
                }
                if self.saved.len() < MAX_SAVED {
                    self.saved.push(Saved { path, ssid });
                }
                Ok(true)
            }
            "vpn" | "wireguard" => {
                let service = if kind == "wireguard" {
                    kind
                } else {
                    text(settings.get("vpn"), "service-type")
                };
                if self.vpns.len() < MAX_VPNS {
                    self.vpns.push(Vpn {
                        path,
                        id: id.chars().take(64).collect(),
                        service,
                        state: LinkState::Off,
                    });
                    self.vpns.sort_by_key(|vpn| vpn.id.to_lowercase());
                    self.link_states();
                }
                Ok(true)
            }
            _ => Ok(had),
        }
    }

    /// Drops what is known about a profile; returns whether it was shown.
    fn forget_profile(&mut self, path: &str) -> bool {
        let before = self.saved.len() + self.vpns.len();
        self.saved.retain(|saved| saved.path != path);
        self.vpns.retain(|vpn| vpn.path != path);
        let hotspot = self.hotspot.as_ref().is_some_and(|h| h.path == path);
        if hotspot {
            self.hotspot = None;
        }
        hotspot || self.saved.len() + self.vpns.len() != before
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
        if let Some(list) = properties.get("ActiveConnections") {
            let paths: Vec<String> = list
                .items()
                .iter()
                .filter_map(Value::as_str)
                .take(MAX_ACTIVE)
                .map(str::to_owned)
                .collect();
            self.active.retain(|active| paths.contains(&active.path));
            for path in &paths {
                if !self.active_paths.contains(path) {
                    let serial = bus.get_all(SERVICE, path, ACTIVE)?;
                    self.expect(serial, Pending::ActiveConnection(path.clone()));
                }
            }
            self.active_paths = paths;
            self.link_states();
        }
        if let Some(path) = properties.get("PrimaryConnection").and_then(Value::as_str)
            && path != self.primary_path
        {
            self.primary_path = path.into();
            self.primary = Primary::None;
            self.primary_kind.clear();
            if path != "/" {
                let serial = bus.get_all(SERVICE, path, ACTIVE)?;
                self.expect(serial, Pending::Primary(path.into()));
            }
        }
        Ok(())
    }

    fn wireless_properties(
        &mut self,
        bus: &mut Bus,
        device: &str,
        properties: &Value,
    ) -> io::Result<()> {
        if let Some(active) = properties.get("ActiveAccessPoint").and_then(Value::as_str)
            && let Some(known) = self.wifi_device(device)
        {
            known.active_ap = active.into();
            self.sync_current();
        }
        if let Some(list) = properties.get("AccessPoints") {
            let paths: Vec<&str> = list.items().iter().filter_map(Value::as_str).collect();
            self.access_points
                .retain(|path, ap| ap.device != device || paths.contains(&path.as_str()));
            for path in paths.into_iter().take(MAX_ACCESS_POINTS) {
                if !self.access_points.contains_key(path) {
                    self.request_access_point(bus, device, path)?;
                }
            }
        }
        Ok(())
    }

    fn request_access_point(&mut self, bus: &mut Bus, device: &str, path: &str) -> io::Result<()> {
        let serial = bus.get_all(SERVICE, path, ACCESS_POINT)?;
        self.expect(serial, Pending::AccessPoint(path.into(), device.into()));
        Ok(())
    }

    /// An adapter was plugged in (`DeviceAdded`): learn whether it is Wi-Fi.
    fn device_added(&mut self, bus: &mut Bus, path: &str) -> io::Result<()> {
        let serial = bus.get_all(SERVICE, path, DEVICE)?;
        self.expect(serial, Pending::Device(path.into()));
        Ok(())
    }

    /// An adapter went away: forget it and what it saw.
    fn device_removed(&mut self, path: &str) -> bool {
        let before = self.devices.len();
        self.devices.retain(|device| device.path != path);
        if self.devices.len() == before {
            return false;
        }
        self.access_points.retain(|_, ap| ap.device != path);
        if self.join_device.as_deref() == Some(path) {
            self.join_device = None;
        }
        self.sync_current();
        true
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
            let (full, secrets) = (self.full, self.secrets);
            *self = Self {
                full,
                secrets,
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
                WIRELESS if self.devices.iter().any(|device| device.path == path) => {
                    self.wireless_properties(bus, path, changed)?
                }
                ACTIVE => {
                    return Ok(changed
                        .get("State")
                        .and_then(Value::as_u32)
                        .is_some_and(|state| self.active_state(path, state, None)));
                }
                DEVICE if self.devices.iter().any(|device| device.path == path) => {
                    if let Some(state) = changed.get("State").and_then(Value::as_u32)
                        && let Some(device) = self.wifi_device(path)
                    {
                        device.state = state;
                        self.sync_current();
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
        if message.is_signal(SERVICE, "DeviceAdded") && path == ROOT {
            if let Some(device) = message.args.first().and_then(Value::as_str) {
                self.device_added(bus, device)?;
            }
            return Ok(false);
        }
        if message.is_signal(SERVICE, "DeviceRemoved") && path == ROOT {
            let device = message.args.first().and_then(Value::as_str).unwrap_or("");
            return Ok(self.device_removed(device));
        }
        if message.interface == WIRELESS && self.devices.iter().any(|device| device.path == path) {
            let ap = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            match message.member.as_str() {
                "AccessPointAdded" if !self.access_points.contains_key(ap) => {
                    self.request_access_point(bus, path, ap)?;
                    return Ok(false);
                }
                "AccessPointRemoved" => return Ok(self.access_points.remove(ap).is_some()),
                _ => return Ok(false),
            }
        }
        if message.is_signal(DEVICE, "StateChanged")
            && self.devices.iter().any(|device| device.path == path)
        {
            let state = message.args.first().and_then(Value::as_u32).unwrap_or(0);
            let reason = message.args.get(2).and_then(Value::as_u32).unwrap_or(0);
            if let Some(device) = self.wifi_device(path) {
                device.state = state;
            }
            self.sync_current();
            // Only the adapter the join runs on ends it.
            let joining = self
                .join_device
                .as_deref()
                .is_none_or(|device| device == path);
            if joining && let Activity::Connecting(ssid) = &self.activity {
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
        if message.is_signal(ACTIVE, "StateChanged") {
            let state = message.args.first().and_then(Value::as_u32).unwrap_or(0);
            let reason = message.args.get(1).and_then(Value::as_u32);
            return Ok(self.active_state(path, state, reason));
        }
        if message.is_signal(CONNECTION, "Updated") {
            let known = self.saved.iter().any(|saved| saved.path == path)
                || self.vpns.iter().any(|vpn| vpn.path == path)
                || self.hotspot.as_ref().is_some_and(|h| h.path == path);
            if known || self.full {
                self.request_settings(bus, path)?;
            }
            return Ok(false);
        }
        if message.interface == SETTINGS {
            let connection = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            match message.member.as_str() {
                "NewConnection" => self.request_settings(bus, connection)?,
                "ConnectionRemoved" => return Ok(self.forget_profile(connection)),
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

/// `NMActiveConnectionStateReason` in words.
fn vpn_failure_text(reason: u32) -> &'static str {
    match reason {
        REASON_NO_SECRETS => "It needs a user name and password",
        REASON_LOGIN_FAILED => "The user name or password was not accepted",
        6 | 7 => "The VPN server did not answer",
        8 => "The VPN plugin is not installed or could not start",
        5 => "The VPN server sent an address Crystal cannot use",
        12 => "The connection it runs over went away",
        _ => "Could not connect",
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
            device: "/dev/1".into(),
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
        nm.devices.push(WifiDevice {
            path: "/dev/1".into(),
            state: STATE_ACTIVATED,
            interface: "wlan0".into(),
            active_ap: "/ap/4".into(),
        });
        nm.sync_current();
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
            unchecked: false,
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
        let refused = connection_settings(
            "Work",
            false,
            Security::Enterprise,
            &Secret::Enterprise(unchecked),
        )
        .unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        let unchecked = SignIn {
            unchecked: true,
            ..unchecked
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

    fn signal(path: &str, interface: &str, member: &str, args: Vec<Value>) -> Message {
        Message {
            kind: Some(Kind::Signal),
            path: path.into(),
            interface: interface.into(),
            member: member.into(),
            args,
            ..Message::default()
        }
    }

    #[test]
    fn adapters_plugged_in_and_out_are_followed() {
        let (a, b) = crystal_sys::net::UnixStream::pair().unwrap();
        let mut bus = Bus::for_test(a);
        let _peer = b;
        let mut nm = NetworkManager::full();
        for path in ["/dev/1", "/dev/2"] {
            nm.devices.push(WifiDevice {
                path: path.into(),
                state: 30,
                ..WifiDevice::default()
            });
        }
        nm.sync_current();
        nm.access_points
            .insert("/ap/1".into(), ap("Home", 50, 2412, 0x108));
        let mut usb = ap("Cafe", 70, 2437, 0);
        usb.device = "/dev/2".into();
        nm.access_points.insert("/ap/2".into(), usb);
        // A plugged-in device is asked about; nothing shows until it answers.
        let added = signal(ROOT, SERVICE, "DeviceAdded", vec![Value::path("/dev/3")]);
        assert!(!nm.handle(&mut bus, &added).unwrap());
        assert!(
            nm.pending
                .iter()
                .any(|(_, p)| matches!(p, Pending::Device(path) if path == "/dev/3"))
        );
        // The second adapter connects: it becomes the current one.
        let connected = signal(
            "/dev/2",
            DEVICE,
            "StateChanged",
            vec![Value::U32(STATE_ACTIVATED), Value::U32(30), Value::U32(0)],
        );
        assert!(nm.handle(&mut bus, &connected).unwrap());
        assert_eq!(nm.device.as_deref(), Some("/dev/2"));
        // Pulled out: it and what it saw are forgotten.
        let removed = signal(ROOT, SERVICE, "DeviceRemoved", vec![Value::path("/dev/2")]);
        assert!(nm.handle(&mut bus, &removed).unwrap());
        assert_eq!(nm.device.as_deref(), Some("/dev/1"));
        assert_eq!(nm.device_state, 30);
        let names: Vec<_> = nm.networks().into_iter().map(|n| n.ssid).collect();
        assert_eq!(names, ["Home"]);
    }

    #[test]
    fn a_new_password_changes_the_saved_profile_in_place() {
        let settings = Value::settings([
            (
                "connection",
                Value::properties([
                    ("id", Value::str("Home")),
                    ("autoconnect-priority", Value::I32(5)),
                ]),
            ),
            (
                "802-11-wireless-security",
                Value::properties([
                    ("key-mgmt", Value::str("sae")),
                    ("psk-flags", Value::U32(0)),
                ]),
            ),
            (
                "ipv4",
                Value::properties([("method", Value::str("manual"))]),
            ),
        ]);
        let updated = with_password(&settings, "correct horse", "wpa-psk").unwrap();
        let security = updated.get("802-11-wireless-security").unwrap();
        assert_eq!(
            security.get("psk").and_then(Value::as_str),
            Some("correct horse")
        );
        assert_eq!(
            security.get("key-mgmt").and_then(Value::as_str),
            Some("sae")
        );
        assert_eq!(
            updated
                .get("ipv4")
                .and_then(|v| v.get("method"))
                .and_then(Value::as_str),
            Some("manual")
        );
        assert!(
            updated
                .get("connection")
                .unwrap()
                .get("autoconnect-priority")
                .is_some()
        );
        // An open profile gains the security section.
        let open = Value::settings([(
            "connection",
            Value::properties([("id", Value::str("Cafe"))]),
        )]);
        let secured = with_password(&open, "12345678", "wpa-psk").unwrap();
        assert_eq!(
            secured
                .get("802-11-wireless-security")
                .and_then(|v| v.get("key-mgmt"))
                .and_then(Value::as_str),
            Some("wpa-psk")
        );
    }

    #[test]
    fn a_64_character_key_must_be_hex() {
        assert!(check_password(&"a1".repeat(32)).is_ok());
        assert!(check_password(&"zz".repeat(32)).is_err());
        assert!(check_password("short").is_err());
        assert!(check_password("eight ch").is_ok());
    }

    #[test]
    fn device_failure_asks_for_a_password_again() {
        let mut nm = NetworkManager::full();
        nm.devices.push(WifiDevice {
            path: "/dev/1".into(),
            ..WifiDevice::default()
        });
        nm.sync_current();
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
mod link_tests {
    use super::*;

    fn properties(entries: Vec<(&str, Value)>) -> Value {
        Value::properties(entries)
    }

    #[test]
    fn hotspot_profiles_share_with_wpa2() {
        let sections = hotspot_settings("crystal", "tidy-lamp-42").unwrap();
        let section = |name: &str| {
            sections
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        assert_eq!(
            section("802-11-wireless")
                .get("mode")
                .and_then(Value::as_str),
            Some("ap")
        );
        assert_eq!(
            section("ipv4").get("method").and_then(Value::as_str),
            Some("shared")
        );
        assert_eq!(
            section("802-11-wireless-security")
                .get("psk")
                .and_then(Value::as_str),
            Some("tidy-lamp-42")
        );
        assert!(hotspot_settings("crystal", "short").is_err());
        assert!(hotspot_settings("", "long enough").is_err());
        assert!(hotspot_settings(&"x".repeat(33), "long enough").is_err());
    }

    #[test]
    fn hotspot_passwords_are_random_and_unambiguous() {
        let a = hotspot_password().unwrap();
        let b = hotspot_password().unwrap();
        assert_eq!(a.len(), 12);
        assert_ne!(a, b);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_alphanumeric() && !"0O1lI".contains(c))
        );
        assert!(hotspot_settings("crystal", &a).is_ok());
    }

    fn test_bus() -> (Bus, crystal_sys::net::UnixStream) {
        let (a, b) = crystal_sys::net::UnixStream::pair().unwrap();
        (Bus::for_test(a), b)
    }

    fn active(path: &str, profile: &str, kind: &str, state: u32) -> Active {
        Active {
            path: path.into(),
            profile: profile.into(),
            kind: kind.into(),
            state,
        }
    }

    /// Wi-Fi on, the cable carrying the internet, every profile read.
    fn wired() -> NetworkManager {
        let mut nm = NetworkManager::network();
        nm.present = true;
        nm.wireless_enabled = Some(true);
        nm.hardware_enabled = true;
        nm.primary_path = "/a/1".into();
        nm.primary = Primary::Wired;
        nm
    }

    fn hotspot(state: LinkState) -> Hotspot {
        Hotspot {
            path: "/s/9".into(),
            ssid: "crystal".into(),
            password: Some("old password".into()),
            state,
        }
    }

    fn hotspot_profile(id: &str, ssid: &str) -> Value {
        Value::settings([
            (
                "connection",
                properties(vec![
                    ("id", Value::str(id)),
                    ("uuid", Value::str("0-1-2")),
                    ("type", Value::str("802-11-wireless")),
                ]),
            ),
            (
                "802-11-wireless",
                properties(vec![
                    ("ssid", Value::bytes(ssid.as_bytes())),
                    ("mode", Value::str("ap")),
                    ("band", Value::str("a")),
                ]),
            ),
        ])
    }

    #[test]
    fn the_hotspot_never_takes_the_only_internet_connection() {
        let (mut bus, _peer) = test_bus();
        let mut nm = NetworkManager::network();
        assert_eq!(nm.hotspot_blocker(), Some(HotspotBlocker::WifiOff));
        nm.wireless_enabled = Some(true);
        nm.hardware_enabled = true;
        nm.present = true;
        assert_eq!(nm.hotspot_blocker(), Some(HotspotBlocker::Checking));
        nm.primary_path = "/".into();
        assert_eq!(nm.hotspot_blocker(), Some(HotspotBlocker::NoUplink));
        nm.primary_path = "/a/1".into();
        nm.primary = Primary::Wifi("Home".into());
        assert_eq!(nm.hotspot_blocker(), Some(HotspotBlocker::WifiIsUplink));
        assert!(nm.set_hotspot(&mut bus, true, "crystal").is_err());
        assert!(nm.pending.is_empty());
        assert!(nm.set_hotspot(&mut bus, false, "").is_ok());
        nm.primary = Primary::Other("LTE".into());
        nm.primary_kind = "gsm".into();
        assert_eq!(nm.hotspot_blocker(), None);
        nm.primary = Primary::Wired;
        assert_eq!(nm.hotspot_blocker(), None);
        assert!(nm.set_hotspot(&mut bus, true, "crystal").is_ok());
        assert_eq!(nm.pending.len(), 1);
    }

    #[test]
    fn a_tunnel_is_shared_only_over_a_wire() {
        let mut nm = wired();
        nm.primary = Primary::Other("Home tunnel".into());
        nm.primary_kind = "wireguard".into();
        nm.active_paths = vec!["/a/1".into(), "/a/2".into()];
        nm.active
            .push(active("/a/1", "/s/1", "wireguard", ACTIVE_ACTIVATED));
        assert_eq!(nm.hotspot_blocker(), Some(HotspotBlocker::Checking));
        nm.active
            .push(active("/a/2", "/s/2", "802-11-wireless", ACTIVE_ACTIVATED));
        assert_eq!(nm.hotspot_blocker(), Some(HotspotBlocker::WifiIsUplink));
        nm.active[1].kind = "802-3-ethernet".into();
        assert_eq!(nm.hotspot_blocker(), None);
        nm.active[1].kind = "loopback".into();
        assert_eq!(nm.hotspot_blocker(), Some(HotspotBlocker::NoUplink));
    }

    #[test]
    fn a_hotspot_with_nothing_to_share_is_stopped_once() {
        let (mut bus, _peer) = test_bus();
        let mut nm = wired();
        nm.hotspot = Some(hotspot(LinkState::On));
        nm.active_paths = vec!["/a/9".into()];
        nm.active
            .push(active("/a/9", "/s/9", "802-11-wireless", ACTIVE_ACTIVATED));
        nm.stop_stranded_hotspot(&mut bus).unwrap();
        assert!(nm.pending.is_empty());
        // The cable is out, and what replaces it is not known yet.
        nm.primary = Primary::None;
        nm.primary_path = "/a/3".into();
        nm.stop_stranded_hotspot(&mut bus).unwrap();
        assert!(nm.pending.is_empty());
        nm.primary_path = "/".into();
        nm.stop_stranded_hotspot(&mut bus).unwrap();
        nm.stop_stranded_hotspot(&mut bus).unwrap();
        assert_eq!(nm.pending.len(), 1);
    }

    #[test]
    fn only_one_hotspot_profile_is_made() {
        let (mut bus, _peer) = test_bus();
        let mut nm = wired();
        nm.pending.push((1, Pending::Connections));
        assert!(nm.set_hotspot(&mut bus, true, "crystal").is_err());
        nm.pending.clear();
        nm.set_hotspot(&mut bus, true, "crystal").unwrap();
        nm.set_hotspot(&mut bus, true, "crystal").unwrap();
        assert_eq!(nm.pending.len(), 1);
        // The cable goes before the profile is made.
        nm.primary_path = "/".into();
        let (_, pending) = nm.pending.remove(0);
        nm.reply(&mut bus, pending, &[Value::path("/s/9")]).unwrap();
        assert!(nm.hotspot_error.is_some());
        assert!(
            !nm.pending
                .iter()
                .any(|(_, pending)| matches!(pending, Pending::Link(_)))
        );
        // Neither a namesake nor someone else's access point replaces it.
        for (path, id) in [("/s/10", HOTSPOT_ID), ("/s/11", "Office AP")] {
            let other = hotspot_profile(id, "other");
            assert!(!nm.profile(&mut bus, path.into(), &other).unwrap());
        }
        assert_eq!(nm.hotspot().map(|h| h.path.as_str()), Some("/s/9"));
        nm.hotspot = None;
        let office = hotspot_profile("Office AP", "other");
        assert!(!nm.profile(&mut bus, "/s/11".into(), &office).unwrap());
        assert!(nm.hotspot().is_none());
    }

    #[test]
    fn changing_the_hotspot_keeps_its_profile() {
        let updated = with_hotspot(
            &hotspot_profile(HOTSPOT_ID, "crystal"),
            "den",
            "new password",
        )
        .unwrap();
        let text = |section: &str, key: &str| {
            updated
                .get(section)
                .and_then(|section| section.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        assert_eq!(text("connection", "uuid").as_deref(), Some("0-1-2"));
        assert_eq!(text("802-11-wireless", "band").as_deref(), Some("a"));
        assert_eq!(
            text("802-11-wireless-security", "psk").as_deref(),
            Some("new password")
        );
        assert_eq!(
            updated
                .get("802-11-wireless")
                .and_then(|wireless| wireless.get("ssid"))
                .and_then(Value::as_bytes),
            Some(b"den".to_vec())
        );
        assert_eq!(updated.signature(), "a{sa{sv}}");
    }

    #[test]
    fn a_refused_hotspot_change_is_not_shown() {
        let (mut bus, _peer) = test_bus();
        let mut nm = wired();
        nm.hotspot = Some(hotspot(LinkState::On));
        nm.configure_hotspot(&mut bus, "den", "new password")
            .unwrap();
        let (_, edit) = nm.pending.remove(0);
        let current = hotspot_profile(HOTSPOT_ID, "crystal");
        nm.reply(&mut bus, edit, &[current]).unwrap();
        let (_, saved) = nm.pending.remove(0);
        let refused = Message {
            kind: Some(Kind::Error),
            ..Message::default()
        };
        assert!(nm.failed(&mut bus, saved.clone(), &refused));
        assert_eq!(nm.hotspot(), Some(&hotspot(LinkState::On)));
        assert!(nm.hotspot_error.is_some());
        assert!(nm.pending.is_empty());
        // Accepted, it restarts with them.
        nm.reply(&mut bus, saved, &[]).unwrap();
        assert_eq!(nm.hotspot().map(|h| h.ssid.as_str()), Some("den"));
        assert!(matches!(nm.pending[..], [(_, Pending::Link(_))]));
    }

    #[test]
    fn a_hotspot_stopped_while_starting_stays_off() {
        let (mut bus, _peer) = test_bus();
        let mut nm = wired();
        nm.hotspot = Some(hotspot(LinkState::Off));
        nm.set_hotspot(&mut bus, true, "").unwrap();
        nm.set_hotspot(&mut bus, false, "").unwrap();
        let (_, link) = nm.pending.remove(0);
        assert!(nm.pending.is_empty());
        nm.reply(&mut bus, link, &[Value::path("/a/9")]).unwrap();
        assert!(matches!(nm.pending[..], [(_, Pending::Action(_))]));
        assert!(nm.cancel.is_none());
    }

    #[test]
    fn a_hotspot_that_never_comes_up_says_so() {
        let mut nm = wired();
        nm.hotspot = Some(hotspot(LinkState::Connecting));
        nm.active
            .push(active("/a/9", "/s/9", "802-11-wireless", ACTIVE_ACTIVATING));
        assert!(nm.active_state("/a/9", ACTIVE_DEACTIVATED, Some(3)));
        assert!(nm.hotspot_error.is_some());
        assert_eq!(nm.hotspot().map(|h| h.state), Some(LinkState::Off));
    }

    #[test]
    fn a_sign_in_goes_on_without_stored_secrets() {
        let (mut bus, _peer) = test_bus();
        let mut nm = NetworkManager::light();
        let settings =
            Value::settings([("vpn", properties(vec![("service-type", Value::str("x"))]))]);
        let pending = Pending::SignInSecrets {
            path: "/s/7".into(),
            settings,
            user: "ada".into(),
            password: "secret".into(),
        };
        nm.failed(&mut bus, pending, &Message::default());
        assert!(matches!(nm.pending[..], [(_, Pending::Connect(_))]));
    }

    #[test]
    fn names_vpn_protocols() {
        assert_eq!(vpn_kind("wireguard"), "WireGuard");
        assert_eq!(
            vpn_kind("org.freedesktop.NetworkManager.openvpn"),
            "OpenVPN"
        );
        assert_eq!(
            vpn_kind("org.freedesktop.NetworkManager.vpnc"),
            "Cisco IPsec"
        );
        assert_eq!(vpn_kind("org.example.ziggy"), "Ziggy");
    }

    #[test]
    fn sign_in_keeps_the_profile_and_saves_the_password() {
        let settings = Value::settings([
            (
                "connection",
                properties(vec![
                    ("id", Value::str("Work")),
                    ("type", Value::str("vpn")),
                ]),
            ),
            (
                "vpn",
                properties(vec![
                    (
                        "service-type",
                        Value::str("org.freedesktop.NetworkManager.openvpn"),
                    ),
                    (
                        "data",
                        string_dict(BTreeMap::from([
                            ("remote".to_owned(), "vpn.example.org".to_owned()),
                            ("password-flags".to_owned(), "1".to_owned()),
                        ])),
                    ),
                ]),
            ),
        ]);
        let stored = Value::settings([(
            "vpn",
            properties(vec![(
                "secrets",
                string_dict(BTreeMap::from([
                    ("password".to_owned(), "old".to_owned()),
                    ("cert-pass".to_owned(), "kept".to_owned()),
                ])),
            )]),
        )]);
        let updated = with_vpn_sign_in(&settings, Some(&stored), "ada", "secret").unwrap();
        let vpn = updated.get("vpn").unwrap();
        let data = string_map(vpn.get("data").unwrap()).unwrap();
        assert_eq!(data["remote"], "vpn.example.org");
        assert_eq!(data["username"], "ada");
        assert_eq!(data["password-flags"], "0");
        let secrets = string_map(vpn.get("secrets").unwrap()).unwrap();
        assert_eq!(secrets["password"], "secret");
        assert_eq!(secrets["cert-pass"], "kept");
        assert_eq!(
            updated
                .get("connection")
                .and_then(|c| c.get("id"))
                .and_then(Value::as_str),
            Some("Work")
        );
        // The settings still marshal as a{sa{sv}}.
        assert_eq!(updated.signature(), "a{sa{sv}}");
    }

    #[test]
    fn a_vpn_that_never_comes_up_asks_to_sign_in() {
        let mut nm = NetworkManager::light();
        nm.vpns.push(Vpn {
            path: "/s/7".into(),
            id: "Work".into(),
            service: "org.freedesktop.NetworkManager.openvpn".into(),
            state: LinkState::Off,
        });
        nm.active_paths.push("/a/1".into());
        nm.active.push(Active {
            path: "/a/1".into(),
            profile: "/s/7".into(),
            kind: "vpn".into(),
            state: ACTIVE_ACTIVATING,
        });
        nm.link_states();
        assert_eq!(
            nm.vpn_active().map(|vpn| vpn.state),
            Some(LinkState::Connecting)
        );
        let message = Message {
            kind: Some(Kind::Signal),
            path: "/a/1".into(),
            interface: ACTIVE.into(),
            member: "StateChanged".into(),
            args: vec![
                Value::U32(ACTIVE_DEACTIVATED),
                Value::U32(REASON_NO_SECRETS),
            ],
            ..Message::default()
        };
        let (a, _b) = crystal_sys::net::UnixStream::pair().unwrap();
        let mut bus = Bus::for_test(a);
        assert!(nm.handle(&mut bus, &message).unwrap());
        let failure = nm.vpn_failure.clone().unwrap();
        assert!(failure.needs_sign_in);
        assert_eq!(failure.id, "Work");
        assert!(nm.vpn_active().is_none());
    }

    #[test]
    fn sorts_profiles_into_networks_vpns_and_the_hotspot() {
        let (a, _b) = crystal_sys::net::UnixStream::pair().unwrap();
        let mut bus = Bus::for_test(a);
        let mut nm = NetworkManager::light();
        let wireguard = Value::settings([(
            "connection",
            properties(vec![
                ("id", Value::str("Home tunnel")),
                ("type", Value::str("wireguard")),
            ]),
        )]);
        assert!(nm.profile(&mut bus, "/s/1".into(), &wireguard).unwrap());
        let hotspot = Value::settings([
            (
                "connection",
                properties(vec![
                    ("id", Value::str(HOTSPOT_ID)),
                    ("type", Value::str("802-11-wireless")),
                ]),
            ),
            (
                "802-11-wireless",
                properties(vec![
                    ("ssid", Value::bytes(b"crystal")),
                    ("mode", Value::str("ap")),
                ]),
            ),
        ]);
        assert!(nm.profile(&mut bus, "/s/2".into(), &hotspot).unwrap());
        let home = Value::settings([
            (
                "connection",
                properties(vec![("type", Value::str("802-11-wireless"))]),
            ),
            (
                "802-11-wireless",
                properties(vec![("ssid", Value::bytes(b"Home"))]),
            ),
        ]);
        // The shell does not keep Wi-Fi networks.
        assert!(!nm.profile(&mut bus, "/s/3".into(), &home).unwrap());
        assert_eq!(nm.vpns().len(), 1);
        assert_eq!(nm.vpns()[0].kind(), "WireGuard");
        assert!(!nm.vpns()[0].plugin());
        assert_eq!(nm.hotspot().map(|h| h.ssid.as_str()), Some("crystal"));
        assert_eq!(nm.known_networks(), 0);
        assert!(nm.forget_profile("/s/2"));
        assert!(nm.hotspot().is_none());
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
