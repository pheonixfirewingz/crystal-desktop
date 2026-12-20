//! System tray host (`org.kde.StatusNotifierWatcher` +
//! `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu`) on one
//! session-bus connection. Zero wakeups while idle: the socket lives in
//! `Shell::sources()` alongside the system bus, pulse, and uevents.

use crate::menu;
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_ui::appicon::{self, AppLogo};
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use crystal_ui::geom::Point;
use crystal_ui::icon::app_glyph;
use crystal_ui::widgets::{MenuAction, MenuItem, MenuSpec};
use std::collections::HashMap;

const WATCHER_BUS: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const DBUSMENU_IFACE: &str = "com.canonical.dbusmenu";
const DBUS_IFACE: &str = "org.freedesktop.DBus";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const INTROSPECTABLE_IFACE: &str = "org.freedesktop.DBus.Introspectable";

const ICON_PROPERTIES: [&str; 5] = [
    "IconName",
    "IconPixmap",
    "IconThemePath",
    "AttentionIconName",
    "AttentionIconPixmap",
];

const MAX_TRAY_ITEMS: usize = 32;
const MAX_PENDING: usize = 64;
const MAX_MENU_ITEMS: usize = 128;
const MAX_MENU_DEPTH: usize = 8;

const WATCHER_INTROSPECTION: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.kde.StatusNotifierWatcher">
    <method name="RegisterStatusNotifierItem">
      <arg name="service" type="s" direction="in"/>
    </method>
    <method name="RegisterStatusNotifierHost">
      <arg name="service" type="s" direction="in"/>
    </method>
    <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
    <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    <property name="ProtocolVersion" type="i" access="read"/>
    <signal name="StatusNotifierItemRegistered">
      <arg name="service" type="s"/>
    </signal>
    <signal name="StatusNotifierItemUnregistered">
      <arg name="service" type="s"/>
    </signal>
    <signal name="StatusNotifierHostRegistered"/>
    <signal name="StatusNotifierHostUnregistered"/>
  </interface>
</node>"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStatus {
    Passive,
    Active,
    NeedsAttention,
}

impl ItemStatus {
    fn parse(text: &str) -> Self {
        if text.eq_ignore_ascii_case("Passive") {
            Self::Passive
        } else if text.eq_ignore_ascii_case("NeedsAttention") {
            Self::NeedsAttention
        } else {
            Self::Active
        }
    }
}

#[derive(Clone, Debug)]
pub struct TrayItem {
    /// Canonical registration key (`"{bus_name}{path}"`).
    pub key: String,
    pub bus_name: String,
    /// Unique D-Bus sender that registered the item.
    pub owner: String,
    pub path: String,
    pub id: String,
    pub title: String,
    pub status: ItemStatus,
    pub icon_name: String,
    pub icon_theme_path: String,
    pub attention_icon_name: String,
    pub item_is_menu: bool,
    pub menu_path: Option<String>,
    pub logo: Option<AppLogo>,
}

impl TrayItem {
    pub fn visible(&self) -> bool {
        self.status != ItemStatus::Passive
    }

    pub fn display_title(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.id.is_empty() {
            &self.id
        } else {
            "App"
        }
    }
}

/// Output from processing readable session-bus messages.
#[derive(Default)]
pub struct TrayUpdate {
    pub changed: bool,
    pub open_menu: Option<(MenuSpec<menu::Action>, Point)>,
}

enum Pending {
    ItemProps {
        key: String,
        /// The app announced a new icon: load it again even when its name
        /// did not change.
        icon_changed: bool,
    },
    Activate {
        key: String,
        anchor: Point,
    },
    MenuLayout {
        key: String,
        anchor: Point,
    },
}

pub struct Tray {
    bus: Option<Bus>,
    items: Vec<TrayItem>,
    pending: HashMap<u32, Pending>,
    /// Refcounts for targeted `NameOwnerChanged` matches (`arg0='<name>'`).
    watched_names: HashMap<String, usize>,
}

fn name_owner_match_rule(name: &str) -> Option<String> {
    if name.is_empty() || name.contains('\'') {
        return None;
    }
    Some(format!(
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{name}'"
    ))
}

impl Tray {
    pub fn open() -> Self {
        let mut tray = Self {
            bus: None,
            items: Vec::new(),
            pending: HashMap::new(),
            watched_names: HashMap::new(),
        };
        tray.connect();
        tray
    }

    /// An empty tray with no bus connection (used in tests and deterministic mode).
    #[cfg(test)]
    pub fn disconnected() -> Self {
        Self {
            bus: None,
            items: Vec::new(),
            pending: HashMap::new(),
            watched_names: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub fn push_test_item(&mut self, item: TrayItem) {
        self.items.push(item);
    }

    fn connect(&mut self) {
        self.items.clear();
        self.pending.clear();
        self.watched_names.clear();
        self.bus = Bus::open(BusKind::Session)
            .and_then(|mut bus| {
                bus.request_name(WATCHER_BUS, 0)?;
                let host = format!("org.kde.StatusNotifierHost-{}", std::process::id());
                let _ = bus.request_name(&host, 0);
                bus.add_match(&format!("type='signal',interface='{ITEM_IFACE}'"))?;
                bus.add_match(&format!(
                    "type='signal',interface='{PROPERTIES_IFACE}',member='PropertiesChanged',arg0='{ITEM_IFACE}'"
                ))?;
                let _ = bus.signal(
                    WATCHER_PATH,
                    WATCHER_IFACE,
                    "StatusNotifierHostRegistered",
                    &[],
                );
                Ok(bus)
            })
            .map_err(|error| eprintln!("crystal-shell: tray bus unavailable: {error}"))
            .ok();
    }

    fn watch_name(&mut self, name: &str) {
        let Some(rule) = name_owner_match_rule(name) else {
            return;
        };
        let count = self.watched_names.entry(name.to_owned()).or_insert(0);
        *count += 1;
        if *count == 1
            && let Some(bus) = &mut self.bus
        {
            let _ = bus.add_match(&rule);
        }
    }

    fn unwatch_name(&mut self, name: &str) {
        let Some(count) = self.watched_names.get_mut(name) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.watched_names.remove(name);
            if let Some(rule) = name_owner_match_rule(name)
                && let Some(bus) = &mut self.bus
            {
                let _ = bus.remove_match(&rule);
            }
        }
    }

    fn watch_item_names(&mut self, bus_name: &str, owner: &str) {
        self.watch_name(bus_name);
        if owner != bus_name {
            self.watch_name(owner);
        }
    }

    fn unwatch_item_names(&mut self, bus_name: &str, owner: &str) {
        self.unwatch_name(bus_name);
        if owner != bus_name {
            self.unwatch_name(owner);
        }
    }

    /// Reconnects after the session bus went away (called once a minute).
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

    pub fn visible_items(&self) -> impl Iterator<Item = &TrayItem> {
        self.items.iter().filter(|item| item.visible())
    }

    pub fn ready(&mut self) -> TrayUpdate {
        let mut update = TrayUpdate::default();
        let messages = {
            let Some(bus) = &mut self.bus else {
                return update;
            };
            match bus.receive() {
                Ok(messages) => messages,
                Err(error) => {
                    eprintln!("crystal-shell: tray bus lost: {error}");
                    self.bus = None;
                    update.changed = !self.items.is_empty();
                    self.items.clear();
                    self.pending.clear();
                    self.watched_names.clear();
                    return update;
                }
            }
        };
        for message in &messages {
            self.handle_message(message, &mut update);
        }
        update
    }

    /// Left-click on a tray icon: opens its DBusMenu if `ItemIsMenu` is set,
    /// otherwise calls `Activate(x, y)` (falling back to DBusMenu on error).
    pub fn activate(&mut self, key: &str, anchor: Point) {
        let Some(item) = self.items.iter().find(|item| item.key == key).cloned() else {
            return;
        };
        if item.item_is_menu && item.menu_path.is_some() {
            self.open_menu(key, anchor);
            return;
        }
        let Some(bus) = &mut self.bus else {
            return;
        };
        let args = [
            Value::I32(anchor.x.round() as i32),
            Value::I32(anchor.y.round() as i32),
        ];
        if let Ok(serial) = bus.call(&item.bus_name, &item.path, ITEM_IFACE, "Activate", &args) {
            self.track(
                serial,
                Pending::Activate {
                    key: item.key,
                    anchor,
                },
            );
        }
    }

    /// Middle-click on a tray icon.
    pub fn secondary_activate(&mut self, key: &str, anchor: Point) {
        let Some(item) = self.items.iter().find(|item| item.key == key) else {
            return;
        };
        let Some(bus) = &mut self.bus else {
            return;
        };
        let args = [
            Value::I32(anchor.x.round() as i32),
            Value::I32(anchor.y.round() as i32),
        ];
        let _ = bus.call_no_reply(
            &item.bus_name,
            &item.path,
            ITEM_IFACE,
            "SecondaryActivate",
            &args,
        );
    }

    /// Right-click (or `ItemIsMenu` left-click) on a tray icon: fetches its
    /// `com.canonical.dbusmenu` layout, or calls `ContextMenu(x, y)` if it has
    /// no menu object.
    pub fn open_menu(&mut self, key: &str, anchor: Point) {
        let Some(item) = self.items.iter().find(|item| item.key == key).cloned() else {
            return;
        };
        let Some(bus) = &mut self.bus else {
            return;
        };
        if let Some(menu_path) = &item.menu_path {
            let _ = bus.call_no_reply(
                &item.bus_name,
                menu_path,
                DBUSMENU_IFACE,
                "AboutToShow",
                &[Value::I32(0)],
            );
            let empty_props = Value::Array {
                item: "s".into(),
                items: Vec::new(),
            };
            if let Ok(serial) = bus.call(
                &item.bus_name,
                menu_path,
                DBUSMENU_IFACE,
                "GetLayout",
                &[Value::I32(0), Value::I32(-1), empty_props],
            ) {
                self.track(
                    serial,
                    Pending::MenuLayout {
                        key: item.key,
                        anchor,
                    },
                );
            }
        } else {
            let args = [
                Value::I32(anchor.x.round() as i32),
                Value::I32(anchor.y.round() as i32),
            ];
            let _ = bus.call_no_reply(&item.bus_name, &item.path, ITEM_IFACE, "ContextMenu", &args);
        }
    }

    /// Sends a `com.canonical.dbusmenu.Event("clicked")` for a chosen menu item.
    pub fn menu_click(&mut self, bus_name: &str, menu_path: &str, id: i32) {
        let Some(bus) = &mut self.bus else {
            return;
        };
        let _ = bus.call_no_reply(
            bus_name,
            menu_path,
            DBUSMENU_IFACE,
            "Event",
            &[
                Value::I32(id),
                Value::str("clicked"),
                Value::variant(Value::I32(0)),
                Value::U32(0),
            ],
        );
    }

    fn track(&mut self, serial: u32, pending: Pending) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.clear();
        }
        self.pending.insert(serial, pending);
    }

    fn handle_message(&mut self, message: &Message, update: &mut TrayUpdate) {
        match message.kind {
            Some(Kind::Call) => self.handle_call(message, update),
            Some(Kind::Signal) => self.handle_signal(message, update),
            Some(Kind::Return | Kind::Error) => self.handle_reply(message, update),
            None => {}
        }
    }

    fn handle_call(&mut self, message: &Message, update: &mut TrayUpdate) {
        if message.path != WATCHER_PATH {
            return;
        }
        match (message.interface.as_str(), message.member.as_str()) {
            (WATCHER_IFACE, "RegisterStatusNotifierItem") => {
                let service = message
                    .args
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let (bus_name, path) = resolve_registration(service, &message.sender);
                let key = format!("{bus_name}{path}");
                let is_new = !self.items.iter().any(|item| item.key == key);
                if is_new && self.items.len() < MAX_TRAY_ITEMS {
                    self.items.push(TrayItem {
                        key: key.clone(),
                        bus_name: bus_name.clone(),
                        owner: message.sender.clone(),
                        path: path.clone(),
                        id: String::new(),
                        title: String::new(),
                        status: ItemStatus::Active,
                        icon_name: String::new(),
                        icon_theme_path: String::new(),
                        attention_icon_name: String::new(),
                        item_is_menu: false,
                        menu_path: None,
                        logo: None,
                    });
                    self.watch_item_names(&bus_name, &message.sender);
                    update.changed = true;
                }
                if let Some(bus) = &mut self.bus {
                    let _ = bus.reply(message, &[]);
                    if is_new {
                        let _ = bus.signal(
                            WATCHER_PATH,
                            WATCHER_IFACE,
                            "StatusNotifierItemRegistered",
                            &[Value::str(key.clone())],
                        );
                    }
                    if let Ok(serial) = bus.get_all(&bus_name, &path, ITEM_IFACE) {
                        self.track(
                            serial,
                            Pending::ItemProps {
                                key,
                                icon_changed: true,
                            },
                        );
                    }
                }
            }
            (WATCHER_IFACE, "RegisterStatusNotifierHost") => {
                if let Some(bus) = &mut self.bus {
                    let _ = bus.reply(message, &[]);
                    let _ = bus.signal(
                        WATCHER_PATH,
                        WATCHER_IFACE,
                        "StatusNotifierHostRegistered",
                        &[],
                    );
                }
            }
            (PROPERTIES_IFACE, "Get") => {
                let prop = message
                    .args
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let value = match prop {
                    "RegisteredStatusNotifierItems" => Some(self.registered_items_value()),
                    "IsStatusNotifierHostRegistered" => Some(Value::Bool(true)),
                    "ProtocolVersion" => Some(Value::I32(0)),
                    _ => None,
                };
                if let Some(bus) = &mut self.bus {
                    match value {
                        Some(val) => {
                            let _ = bus.reply(message, &[Value::variant(val)]);
                        }
                        None => {
                            let _ = bus.reply_error(
                                message,
                                "org.freedesktop.DBus.Error.UnknownProperty",
                                "Unknown watcher property",
                            );
                        }
                    }
                }
            }
            (PROPERTIES_IFACE, "GetAll") => {
                let props = Value::properties([
                    (
                        "RegisteredStatusNotifierItems",
                        self.registered_items_value(),
                    ),
                    ("IsStatusNotifierHostRegistered", Value::Bool(true)),
                    ("ProtocolVersion", Value::I32(0)),
                ]);
                if let Some(bus) = &mut self.bus {
                    let _ = bus.reply(message, &[props]);
                }
            }
            (INTROSPECTABLE_IFACE, "Introspect") => {
                if let Some(bus) = &mut self.bus {
                    let _ = bus.reply(message, &[Value::str(WATCHER_INTROSPECTION)]);
                }
            }
            _ => {
                if let Some(bus) = &mut self.bus {
                    let _ = bus.reply_error(
                        message,
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "Unknown StatusNotifierWatcher method",
                    );
                }
            }
        }
    }

    fn handle_signal(&mut self, message: &Message, update: &mut TrayUpdate) {
        if message.is_signal(DBUS_IFACE, "NameOwnerChanged") {
            let name = message
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            let new_owner = message
                .args
                .get(2)
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !name.is_empty() && new_owner.is_empty() {
                self.remove_items(update, |item| item.bus_name == name || item.owner == name);
            }
            return;
        }

        let is_item_signal = message.interface == ITEM_IFACE
            || (message.is_signal(PROPERTIES_IFACE, "PropertiesChanged")
                && message.args.first().and_then(Value::as_str) == Some(ITEM_IFACE));
        if !is_item_signal {
            return;
        }
        let icon_changed = announces_icon(message);
        let matching: Vec<(String, String, String)> = self
            .items
            .iter()
            .filter(|item| {
                (item.owner == message.sender || item.bus_name == message.sender)
                    && (message.path.is_empty() || item.path == message.path)
            })
            .map(|item| (item.key.clone(), item.bus_name.clone(), item.path.clone()))
            .collect();
        for (key, bus_name, path) in matching {
            let serial = self
                .bus
                .as_mut()
                .and_then(|bus| bus.get_all(&bus_name, &path, ITEM_IFACE).ok());
            if let Some(serial) = serial {
                self.track(serial, Pending::ItemProps { key, icon_changed });
            }
        }
    }

    /// Drops the items `gone` picks and tells the bus they left.
    fn remove_items(&mut self, update: &mut TrayUpdate, gone: impl Fn(&TrayItem) -> bool) {
        let removed: Vec<TrayItem> = self.items.extract_if(.., |item| gone(item)).collect();
        for item in removed {
            update.changed = true;
            self.unwatch_item_names(&item.bus_name, &item.owner);
            if let Some(bus) = &mut self.bus {
                let _ = bus.signal(
                    WATCHER_PATH,
                    WATCHER_IFACE,
                    "StatusNotifierItemUnregistered",
                    &[Value::str(item.key)],
                );
            }
        }
    }

    fn handle_reply(&mut self, message: &Message, update: &mut TrayUpdate) {
        let Some(reply_serial) = message.reply_serial else {
            return;
        };
        let Some(pending) = self.pending.remove(&reply_serial) else {
            return;
        };
        match pending {
            Pending::ItemProps { key, icon_changed } => {
                if name_has_no_owner(message) {
                    // The app left before its `NameOwnerChanged` match took
                    // effect, so no signal will say so.
                    self.remove_items(update, |item| item.key == key);
                    return;
                }
                if message.kind != Some(Kind::Return) {
                    return;
                }
                let Some(props) = message.args.first() else {
                    return;
                };
                if let Some(item) = self.items.iter_mut().find(|item| item.key == key)
                    && apply_item_properties(item, props, icon_changed)
                {
                    update.changed = true;
                }
            }
            Pending::Activate { key, anchor } => {
                if message.kind == Some(Kind::Error)
                    && self
                        .items
                        .iter()
                        .any(|item| item.key == key && item.menu_path.is_some())
                {
                    self.open_menu(&key, anchor);
                }
            }
            Pending::MenuLayout { key, anchor } => {
                if message.kind != Some(Kind::Return) {
                    return;
                }
                let Some(item) = self.items.iter().find(|item| item.key == key) else {
                    return;
                };
                let Some(menu_path) = item.menu_path.as_deref() else {
                    return;
                };
                let Some(root) = message.args.get(1) else {
                    return;
                };
                if let Some(spec) = build_dbusmenu(item, menu_path, root) {
                    update.open_menu = Some((spec, anchor));
                }
            }
        }
    }

    fn registered_items_value(&self) -> Value {
        Value::Array {
            item: "s".into(),
            items: self
                .items
                .iter()
                .map(|item| Value::str(item.key.clone()))
                .collect(),
        }
    }
}

/// Resolves the `service` argument to `RegisterStatusNotifierItem`:
/// - `"/path"` (Electron, libappindicator, Chromium) -> `(sender, "/path")`
/// - `"bus.name"` (Qt, KDE) -> `("bus.name", "/StatusNotifierItem")`
fn resolve_registration(service: &str, sender: &str) -> (String, String) {
    if service.starts_with('/') {
        (sender.to_owned(), service.to_owned())
    } else if !service.is_empty() {
        (service.to_owned(), "/StatusNotifierItem".into())
    } else {
        (sender.to_owned(), "/StatusNotifierItem".into())
    }
}

/// Whether an item signal says its icon changed: `NewIcon`,
/// `NewAttentionIcon`, `NewIconThemePath`, or a `PropertiesChanged` naming an
/// icon property.
fn announces_icon(message: &Message) -> bool {
    if message.interface == ITEM_IFACE {
        return message.member.contains("Icon");
    }
    let names_icon = |value: &Value| {
        value
            .as_str()
            .is_some_and(|name| ICON_PROPERTIES.contains(&name))
    };
    let changed = message.args.get(1).is_some_and(|changed| {
        ICON_PROPERTIES
            .iter()
            .any(|name| changed.get(name).is_some())
    });
    changed
        || message
            .args
            .get(2)
            .is_some_and(|invalidated| invalidated.items().iter().any(names_icon))
}

/// Whether `message` is the bus answering that nobody owns the called name.
fn name_has_no_owner(message: &Message) -> bool {
    message.kind == Some(Kind::Error)
        && message.sender == DBUS_IFACE
        && matches!(
            message.error_name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
        )
}

fn logos_equal(a: Option<&AppLogo>, b: Option<&AppLogo>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.width == b.width && a.height == b.height && a.pixels == b.pixels,
        _ => false,
    }
}

/// Updates `item` from a `Properties.GetAll` `a{sv}` reply; returns whether
/// anything visible changed. The logo is loaded again only when the app
/// announced a new icon (`icon_changed`) or a property choosing it changed.
fn apply_item_properties(item: &mut TrayItem, props: &Value, icon_changed: bool) -> bool {
    let prev_status = item.status;
    let prev_title = item.title.clone();
    let prev_id = item.id.clone();
    let prev_icon_name = item.icon_name.clone();
    let prev_icon_theme_path = item.icon_theme_path.clone();
    let prev_attention_icon = item.attention_icon_name.clone();

    if let Some(id) = props.get("Id").and_then(Value::as_str) {
        item.id = id.to_owned();
    }
    if let Some(title) = props.get("Title").and_then(Value::as_str) {
        item.title = title.to_owned();
    }
    if let Some(status) = props.get("Status").and_then(Value::as_str) {
        item.status = ItemStatus::parse(status);
    }
    if let Some(name) = props.get("IconName").and_then(Value::as_str) {
        item.icon_name = name.to_owned();
    }
    if let Some(path) = props.get("IconThemePath").and_then(Value::as_str) {
        item.icon_theme_path = path.to_owned();
    }
    if let Some(name) = props.get("AttentionIconName").and_then(Value::as_str) {
        item.attention_icon_name = name.to_owned();
    }
    if let Some(is_menu) = props.get("ItemIsMenu").and_then(Value::as_bool) {
        item.item_is_menu = is_menu;
    }
    if let Some(menu) = props.get("Menu").and_then(Value::as_str) {
        item.menu_path = (!menu.is_empty() && menu != "/").then(|| menu.to_owned());
    }

    let icon_props_changed = item.status != prev_status
        || item.id != prev_id
        || item.icon_name != prev_icon_name
        || item.icon_theme_path != prev_icon_theme_path
        || item.attention_icon_name != prev_attention_icon;
    let has_pixmap = props
        .get("IconPixmap")
        .is_some_and(|v| !v.items().is_empty());
    let has_attention_pixmap = props
        .get("AttentionIconPixmap")
        .is_some_and(|v| !v.items().is_empty());
    let should_reload_logo = icon_changed
        || icon_props_changed
        || item.logo.is_none()
        || (item.icon_name.is_empty() && has_pixmap)
        || (item.status == ItemStatus::NeedsAttention
            && item.attention_icon_name.is_empty()
            && has_attention_pixmap);

    let mut logo_changed = false;
    if should_reload_logo {
        let theme_path =
            (!item.icon_theme_path.is_empty()).then_some(item.icon_theme_path.as_str());
        let mut logo = None;
        if item.status == ItemStatus::NeedsAttention {
            if !item.attention_icon_name.is_empty() {
                logo = appicon::load_with_theme_path(&item.attention_icon_name, theme_path);
            }
            if logo.is_none()
                && let Some(pixmaps) = props.get("AttentionIconPixmap")
            {
                logo = decode_pixmap_list(pixmaps);
            }
        }
        if logo.is_none() && !item.icon_name.is_empty() {
            logo = appicon::load_with_theme_path(&item.icon_name, theme_path);
        }
        if logo.is_none()
            && let Some(pixmaps) = props.get("IconPixmap")
        {
            logo = decode_pixmap_list(pixmaps);
        }
        if logo.is_none() && !item.id.is_empty() {
            logo = appicon::load_with_theme_path(&item.id, theme_path);
        }
        if !logos_equal(item.logo.as_ref(), logo.as_ref()) {
            item.logo = logo;
            logo_changed = true;
        }
    }

    item.status != prev_status
        || item.title != prev_title
        || item.id != prev_id
        || item.icon_name != prev_icon_name
        || item.attention_icon_name != prev_attention_icon
        || logo_changed
}

/// Decodes the best icon from an `a(iiay)` StatusNotifierItem pixmap list.
fn decode_pixmap_list(value: &Value) -> Option<AppLogo> {
    let mut best: Option<(u32, u32, &Value)> = None;
    let mut best_score = u32::MAX;
    for entry in value.items() {
        let [w, h, data] = entry.fields() else {
            continue;
        };
        let (Some(w), Some(h)) = (w.as_u32(), h.as_u32()) else {
            continue;
        };
        if w == 0 || h == 0 {
            continue;
        }
        let dim = w.max(h);
        // Prefer the smallest icon >= 24px; otherwise the largest icon < 24px.
        let score = if dim >= 24 {
            dim - 24
        } else {
            10_000 + (24 - dim)
        };
        if score < best_score {
            best_score = score;
            best = Some((w, h, data));
        }
    }
    let (w, h, data) = best?;
    if let Some(bytes) = data.as_byte_slice() {
        return appicon::from_argb_be(w, h, bytes);
    }
    let bytes = data.as_bytes()?;
    appicon::from_argb_be(w, h, &bytes)
}

/// Converts a `com.canonical.dbusmenu` `GetLayout` root `(ia{sv}av)` into a
/// Crystal `MenuSpec`.
pub fn build_dbusmenu(
    item: &TrayItem,
    menu_path: &str,
    root: &Value,
) -> Option<MenuSpec<menu::Action>> {
    let mut budget = MAX_MENU_ITEMS;
    let items = parse_menu_children(&item.bus_name, menu_path, root, 0, &mut budget);
    if items.is_empty() {
        return None;
    }
    let title = item.display_title();
    let glyph = app_glyph(if !item.id.is_empty() { &item.id } else { title }).0;
    Some(MenuSpec::new(items).with_header(title, glyph))
}

fn parse_menu_children(
    bus_name: &str,
    menu_path: &str,
    node: &Value,
    depth: usize,
    budget: &mut usize,
) -> Vec<MenuItem<menu::Action>> {
    if depth >= MAX_MENU_DEPTH || *budget == 0 {
        return Vec::new();
    }
    let [_, _, children] = node.fields() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for child in children.items() {
        if *budget == 0 {
            break;
        }
        let child = child.unvariant();
        let [id_val, props, sub_children] = child.fields() else {
            continue;
        };
        let Some(id) = id_val.as_i64().and_then(|v| i32::try_from(v).ok()) else {
            continue;
        };
        if props.get("visible").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        if props.get("type").and_then(Value::as_str) == Some("separator") {
            out.push(MenuItem::Separator);
            continue;
        }
        let raw_label = props
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = strip_mnemonic(raw_label);
        if label.is_empty() {
            continue;
        }
        *budget -= 1;
        let is_submenu = props.get("children-display").and_then(Value::as_str) == Some("submenu")
            || !sub_children.items().is_empty();
        if is_submenu {
            let sub = parse_menu_children(bus_name, menu_path, child, depth + 1, budget);
            if !sub.is_empty() {
                out.push(MenuItem::Submenu {
                    label,
                    glyph: None,
                    items: sub,
                });
            }
            continue;
        }
        let mut action = MenuAction::new(
            label,
            None,
            menu::Action::TrayMenuItem {
                bus_name: bus_name.to_owned(),
                menu_path: menu_path.to_owned(),
                id,
            },
        );
        if props.get("enabled").and_then(Value::as_bool) == Some(false) {
            action = action.disabled();
        }
        if props.get("disposition").and_then(Value::as_str) == Some("alert") {
            action = action.destructive();
        }
        if matches!(
            props.get("toggle-type").and_then(Value::as_str),
            Some("checkmark" | "radio")
        ) && props.get("toggle-state").and_then(Value::as_i64) == Some(1)
        {
            action.checked = true;
        }
        out.push(action.into());
    }
    out
}

/// Strips GTK/Qt mnemonic underscores (`"_Quit"` -> `"Quit"`, `"A__B"` -> `"A_B"`).
fn strip_mnemonic(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '_' {
            if chars.peek() == Some(&'_') {
                out.push('_');
                chars.next();
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_both_service_and_object_path_registrations() {
        assert_eq!(
            resolve_registration("/org/ayatana/NotificationItem/t3code", ":1.42"),
            (
                ":1.42".into(),
                "/org/ayatana/NotificationItem/t3code".into()
            )
        );
        assert_eq!(
            resolve_registration("org.kde.StatusNotifierItem-123-1", ":1.42"),
            (
                "org.kde.StatusNotifierItem-123-1".into(),
                "/StatusNotifierItem".into()
            )
        );
    }

    #[test]
    fn strips_mnemonic_underscores() {
        assert_eq!(strip_mnemonic("_Show T3 Code"), "Show T3 Code");
        assert_eq!(strip_mnemonic("Foo__Bar"), "Foo_Bar");
    }

    #[test]
    fn parses_dbusmenu_layout_into_menu_spec() {
        let item = TrayItem {
            key: ":1.42/org/ayatana/NotificationItem/t3code".into(),
            bus_name: ":1.42".into(),
            owner: ":1.42".into(),
            path: "/org/ayatana/NotificationItem/t3code".into(),
            id: "t3code".into(),
            title: "T3 Code".into(),
            status: ItemStatus::Active,
            icon_name: String::new(),
            icon_theme_path: String::new(),
            attention_icon_name: String::new(),
            item_is_menu: false,
            menu_path: Some("/com/canonical/menu".into()),
            logo: None,
        };
        let node = |id: i32, props: Vec<(&str, Value)>, children: Vec<Value>| {
            Value::variant(Value::Struct(vec![
                Value::I32(id),
                Value::properties(props),
                Value::Array {
                    item: "v".into(),
                    items: children,
                },
            ]))
        };
        let root = Value::Struct(vec![
            Value::I32(0),
            Value::properties([]),
            Value::Array {
                item: "v".into(),
                items: vec![
                    node(1, vec![("label", Value::str("_Show"))], vec![]),
                    node(2, vec![("type", Value::str("separator"))], vec![]),
                    node(
                        3,
                        vec![
                            ("label", Value::str("Hidden")),
                            ("visible", Value::Bool(false)),
                        ],
                        vec![],
                    ),
                    node(
                        4,
                        vec![
                            ("label", Value::str("_Quit")),
                            ("enabled", Value::Bool(true)),
                        ],
                        vec![],
                    ),
                ],
            },
        ]);
        let spec = build_dbusmenu(&item, "/com/canonical/menu", &root).expect("menu spec");
        assert_eq!(spec.title.as_deref(), Some("T3 Code"));
        assert_eq!(spec.items.len(), 3);
        match &spec.items[0] {
            MenuItem::Action(action) => {
                assert_eq!(action.label, "Show");
                assert_eq!(
                    action.msg,
                    menu::Action::TrayMenuItem {
                        bus_name: ":1.42".into(),
                        menu_path: "/com/canonical/menu".into(),
                        id: 1,
                    }
                );
            }
            other => panic!("expected action, got {other:?}"),
        }
        assert!(matches!(spec.items[1], MenuItem::Separator));
    }

    #[test]
    fn decodes_argb_be_pixmap_list() {
        // 1x1 opaque red pixel in big-endian ARGB: [0xff, 0xff, 0x00, 0x00]
        let list = Value::Array {
            item: "(iiay)".into(),
            items: vec![Value::Struct(vec![
                Value::I32(1),
                Value::I32(1),
                Value::bytes(&[0xff, 0xff, 0x00, 0x00]),
            ])],
        };
        let logo = decode_pixmap_list(&list).expect("decoded pixmap");
        assert_eq!((logo.width, logo.height), (1, 1));
        assert_eq!(logo.pixels.as_ref(), &[0xffff_0000]);
    }

    fn pixmap(argb: [u8; 4]) -> Value {
        Value::Array {
            item: "(iiay)".into(),
            items: vec![Value::Struct(vec![
                Value::I32(1),
                Value::I32(1),
                Value::bytes(&argb),
            ])],
        }
    }

    fn item(bus_name: &str) -> TrayItem {
        TrayItem {
            key: format!("{bus_name}/Item"),
            bus_name: bus_name.into(),
            owner: bus_name.into(),
            path: "/Item".into(),
            id: String::new(),
            title: String::new(),
            status: ItemStatus::Active,
            icon_name: String::new(),
            icon_theme_path: String::new(),
            attention_icon_name: String::new(),
            item_is_menu: false,
            menu_path: None,
            logo: None,
        }
    }

    #[test]
    fn a_new_pixmap_shows_though_the_icon_name_stays() {
        let props = |argb| {
            Value::properties([
                ("IconName", Value::str("crystal-test-no-such-icon")),
                ("IconPixmap", pixmap(argb)),
            ])
        };
        let logo = |item: &TrayItem| item.logo.as_ref().map(|logo| logo.pixels[0]);
        let mut item = item(":1.42");
        assert!(apply_item_properties(
            &mut item,
            &props([255, 255, 0, 0]),
            true
        ));
        assert_eq!(logo(&item), Some(0xffff_0000));
        // Another property's signal does not load the icon again.
        let green = props([255, 0, 255, 0]);
        assert!(!apply_item_properties(&mut item, &green, false));
        assert_eq!(logo(&item), Some(0xffff_0000));
        assert!(apply_item_properties(&mut item, &green, true));
        assert_eq!(logo(&item), Some(0xff00_ff00));
    }

    #[test]
    fn icon_signals_are_told_from_the_others() {
        let item_signal = |member: &str| Message {
            kind: Some(Kind::Signal),
            interface: ITEM_IFACE.into(),
            member: member.into(),
            ..Message::default()
        };
        assert!(announces_icon(&item_signal("NewIcon")));
        assert!(announces_icon(&item_signal("NewAttentionIcon")));
        assert!(!announces_icon(&item_signal("NewTitle")));
        let properties = |changed: &str, invalidated: &str| Message {
            kind: Some(Kind::Signal),
            interface: PROPERTIES_IFACE.into(),
            member: "PropertiesChanged".into(),
            args: vec![
                Value::str(ITEM_IFACE),
                Value::properties([(changed, Value::str("x"))]),
                Value::Array {
                    item: "s".into(),
                    items: vec![Value::str(invalidated)],
                },
            ],
            ..Message::default()
        };
        assert!(announces_icon(&properties("IconName", "Title")));
        assert!(announces_icon(&properties("Title", "IconPixmap")));
        assert!(!announces_icon(&properties("Title", "Status")));
    }

    #[test]
    fn an_item_whose_app_already_left_is_removed() {
        let reply = |sender: &str, error: &str| Message {
            kind: Some(Kind::Error),
            reply_serial: Some(7),
            sender: sender.into(),
            error_name: format!("org.freedesktop.DBus.Error.{error}"),
            ..Message::default()
        };
        let items_after = |message: &Message| {
            let mut tray = Tray::disconnected();
            tray.push_test_item(item(":1.42"));
            tray.push_test_item(item(":1.43"));
            tray.watch_item_names(":1.42", ":1.42");
            tray.track(
                7,
                Pending::ItemProps {
                    key: ":1.42/Item".into(),
                    icon_changed: true,
                },
            );
            let mut update = TrayUpdate::default();
            tray.handle_message(message, &mut update);
            assert_eq!(update.changed, tray.items.len() == 1);
            assert_eq!(tray.watched_names.is_empty(), update.changed);
            tray.items.len()
        };
        assert_eq!(items_after(&reply(DBUS_IFACE, "ServiceUnknown")), 1);
        assert_eq!(items_after(&reply(DBUS_IFACE, "NameHasNoOwner")), 1);
        // A live app that answers with an error keeps its item.
        assert_eq!(items_after(&reply(DBUS_IFACE, "NoReply")), 2);
        assert_eq!(items_after(&reply(":1.42", "ServiceUnknown")), 2);
    }

    #[test]
    fn unchanged_tray_properties_do_not_report_changed() {
        let mut item = TrayItem {
            key: ":1.42/Item".into(),
            bus_name: ":1.42".into(),
            owner: ":1.42".into(),
            path: "/Item".into(),
            id: String::new(),
            title: String::new(),
            status: ItemStatus::Active,
            icon_name: String::new(),
            icon_theme_path: String::new(),
            attention_icon_name: String::new(),
            item_is_menu: false,
            menu_path: None,
            logo: None,
        };
        let pixmap = Value::Array {
            item: "(iiay)".into(),
            items: vec![Value::Struct(vec![
                Value::I32(1),
                Value::I32(1),
                Value::bytes(&[0xff, 0x00, 0xff, 0x00]),
            ])],
        };
        let props = Value::properties([
            ("Id", Value::str("app")),
            ("Title", Value::str("App")),
            ("Status", Value::str("Active")),
            ("IconPixmap", pixmap),
        ]);
        assert!(apply_item_properties(&mut item, &props, true));
        let first_logo = item.logo.clone().expect("logo loaded");
        // Re-applying identical properties must not report a change or replace the Arc.
        assert!(!apply_item_properties(&mut item, &props, true));
        assert_eq!(item.logo.as_ref(), Some(&first_logo));
    }
}
