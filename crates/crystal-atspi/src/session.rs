//! `org.a11y.Bus` on the session bus: how apps not started by Crystal
//! (D-Bus activated, Flatpak behind its proxy) find the private bus, and
//! `org.a11y.Status`, which toolkits read to decide whether to export
//! their trees at all. Taking the name also keeps the host's shared
//! AT-SPI bus from being started for this session's apps.

use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::io;

const NAME: &str = "org.a11y.Bus";
const PATH: &str = "/org/a11y/bus";
const STATUS: &str = "org.a11y.Status";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// `DBUS_NAME_FLAG_REPLACE_EXISTING | DBUS_NAME_FLAG_DO_NOT_QUEUE`: a
/// nested session leaves the outer one's name alone.
const NAME_FLAGS: u32 = 2 | 4;

const INTROSPECT: &str = r#"<node><interface name="org.a11y.Bus"><method name="GetAddress"><arg direction="out" type="s"/></method></interface><interface name="org.a11y.Status"><property name="IsEnabled" type="b" access="readwrite"/><property name="ScreenReaderEnabled" type="b" access="readwrite"/></interface></node>"#;

pub struct SessionBus {
    bus: Bus,
    address: String,
    enabled: bool,
}

impl SessionBus {
    /// Connects and asks for `org.a11y.Bus`. `None` without a session bus.
    pub fn open(address: String) -> Option<Self> {
        let mut bus = Bus::open(BusKind::Session).ok()?;
        bus.request_name(NAME, NAME_FLAGS).ok()?;
        Some(Self {
            bus,
            address,
            enabled: false,
        })
    }

    pub fn bus(&self) -> &Bus {
        &self.bus
    }

    /// The screen reader or the AI connection was switched on or off.
    pub fn set_enabled(&mut self, on: bool) -> io::Result<()> {
        if on == self.enabled {
            return Ok(());
        }
        self.enabled = on;
        self.bus.signal(
            PATH,
            PROPERTIES,
            "PropertiesChanged",
            &[
                Value::str(STATUS),
                self.status(),
                Value::Array {
                    item: "s".into(),
                    items: Vec::new(),
                },
            ],
        )
    }

    fn status(&self) -> Value {
        Value::properties([
            ("IsEnabled", Value::Bool(self.enabled)),
            ("ScreenReaderEnabled", Value::Bool(self.enabled)),
        ])
    }

    /// Answers what arrived. An error means the session bus went away.
    pub fn readable(&mut self) -> io::Result<()> {
        for message in self.bus.receive()? {
            if message.kind == Some(Kind::Call) {
                self.call(&message)?;
            }
        }
        Ok(())
    }

    fn call(&mut self, call: &Message) -> io::Result<()> {
        if call.path != PATH {
            return self.bus.reply_error(
                call,
                "org.freedesktop.DBus.Error.UnknownObject",
                "no such object",
            );
        }
        let arg = |index: usize| call.args.get(index).and_then(Value::as_str).unwrap_or("");
        match (call.interface.as_str(), call.member.as_str()) {
            ("org.a11y.Bus" | "", "GetAddress") => {
                let address = self.address.clone();
                self.bus.reply(call, &[Value::str(address)])
            }
            (PROPERTIES, "Get") if arg(0) == STATUS => match arg(1) {
                "IsEnabled" | "ScreenReaderEnabled" => {
                    let on = self.enabled;
                    self.bus.reply(call, &[Value::variant(Value::Bool(on))])
                }
                _ => self.bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.UnknownProperty",
                    "no such property",
                ),
            },
            (PROPERTIES, "GetAll") if arg(0) == STATUS => {
                let status = self.status();
                self.bus.reply(call, &[status])
            }
            (PROPERTIES, "GetAll") => self.bus.reply(call, &[Value::properties([])]),
            // Only Settings switches accessibility on.
            (PROPERTIES, "Set") => self.bus.reply_error(
                call,
                "org.freedesktop.DBus.Error.PropertyReadOnly",
                "switched in Crystal's Settings",
            ),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => {
                self.bus.reply(call, &[Value::str(INTROSPECT)])
            }
            ("org.freedesktop.DBus.Peer", "Ping") => self.bus.reply(call, &[]),
            _ => self.bus.reply_error(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "not supported",
            ),
        }
    }
}
