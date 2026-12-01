//! MPRIS media controls (`org.mpris.MediaPlayer2.*`) for Quick Settings,
//! the notification centre, and the lock screen.
//!
//! One session-bus connection in the shell's poll set. Players are found
//! with `ListNames` and followed through `NameOwnerChanged` and
//! `PropertiesChanged`; nothing is polled, so a paused player costs no
//! wakeups. Position is never tracked (it would need a timer).

use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::collections::HashMap;
use std::io;

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const ROOT: &str = "org.mpris.MediaPlayer2";
/// Players followed at once; more are ignored.
const MAX_PLAYERS: usize = 16;
/// Longest title, artist, and name kept.
const MAX_TEXT: usize = 120;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    #[default]
    Stopped,
}

/// One player and what it reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Player {
    /// Well-known name (`org.mpris.MediaPlayer2.firefox.instance12`).
    pub name: String,
    /// Unique connection name signals come from.
    pub owner: String,
    /// `Identity` ("Firefox"), or the name's suffix.
    pub identity: String,
    pub title: String,
    pub artist: String,
    pub status: Status,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_control: bool,
    /// When it last started playing (higher is more recent).
    played: u64,
}

impl Player {
    /// "Title — Artist", or what there is.
    pub fn line(&self) -> String {
        match (self.title.is_empty(), self.artist.is_empty()) {
            (false, false) => format!("{} — {}", self.title, self.artist),
            (false, true) => self.title.clone(),
            (true, false) => self.artist.clone(),
            (true, true) => self.identity.clone(),
        }
    }
}

/// A playback command for the current player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    PlayPause,
    Next,
    Previous,
}

impl Command {
    /// The media key that sends it (evdev codes).
    pub fn from_key(key: u32) -> Option<Self> {
        match key {
            163 => Some(Self::Next),
            164 | 200 | 201 => Some(Self::PlayPause),
            165 => Some(Self::Previous),
            _ => None,
        }
    }
}

enum Pending {
    /// `ListNames`.
    Names,
    /// `GetAll` on the player or root interface of `name`.
    Properties { name: String },
}

pub struct Media {
    bus: Bus,
    players: Vec<Player>,
    pending: HashMap<u32, Pending>,
    clock: u64,
}

fn bounded(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

impl Media {
    pub fn start() -> io::Result<Self> {
        let mut bus = Bus::open(BusKind::Session)?;
        bus.add_match(&format!(
            "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',\
             arg0namespace='{ROOT}'"
        ))?;
        bus.add_match(&format!(
            "type='signal',interface='org.freedesktop.DBus.Properties',\
             member='PropertiesChanged',path='{PATH}'"
        ))?;
        let serial = bus.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListNames",
            &[],
        )?;
        let mut pending = HashMap::new();
        pending.insert(serial, Pending::Names);
        Ok(Self {
            bus,
            players: Vec::new(),
            pending,
            clock: 0,
        })
    }

    pub fn fd(&self) -> crystal_sys::fd::BorrowedFd<'_> {
        use crystal_sys::fd::AsFd;
        self.bus.as_fd()
    }

    /// The player to show and control: the one playing most recently, or
    /// the first one paused.
    pub fn current(&self) -> Option<&Player> {
        self.players
            .iter()
            .filter(|p| p.status == Status::Playing)
            .max_by_key(|p| p.played)
            .or_else(|| {
                self.players
                    .iter()
                    .filter(|p| p.status == Status::Paused)
                    .max_by_key(|p| p.played)
            })
            .or_else(|| self.players.iter().find(|p| !p.title.is_empty()))
    }

    pub fn send(&mut self, command: Command) {
        let Some(player) = self.current() else {
            return;
        };
        if !player.can_control {
            return;
        }
        let member = match command {
            Command::PlayPause => "PlayPause",
            Command::Next => "Next",
            Command::Previous => "Previous",
        };
        let name = player.name.clone();
        if let Err(error) = self.bus.call_no_reply(&name, PATH, PLAYER, member, &[]) {
            eprintln!("crystal-shell: media {member}: {error}");
        }
    }

    /// Reads the bus; returns whether what is shown changed. An error means
    /// the bus went away.
    pub fn dispatch(&mut self) -> io::Result<bool> {
        let before = self.current().cloned();
        let messages = self.bus.receive()?;
        for message in messages {
            self.handle(&message);
        }
        Ok(self.current() != before.as_ref())
    }

    fn watch(&mut self, name: &str) {
        if !name.starts_with(PREFIX)
            || self.players.iter().any(|p| p.name == name)
            || self.players.len() >= MAX_PLAYERS
        {
            return;
        }
        self.players.push(Player {
            name: name.to_owned(),
            identity: bounded(
                name.trim_start_matches(PREFIX)
                    .split('.')
                    .next()
                    .unwrap_or(""),
            ),
            ..Player::default()
        });
        for interface in [ROOT, PLAYER] {
            if let Ok(serial) = self.bus.call(
                name,
                PATH,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                &[Value::str(interface)],
            ) {
                self.pending.insert(
                    serial,
                    Pending::Properties {
                        name: name.to_owned(),
                    },
                );
            }
        }
    }

    fn handle(&mut self, message: &Message) {
        if matches!(message.kind, Some(Kind::Return | Kind::Error))
            && let Some(pending) = message.reply_serial.and_then(|s| self.pending.remove(&s))
        {
            if message.kind == Some(Kind::Error) {
                return;
            }
            match pending {
                Pending::Names => {
                    let names: Vec<String> = message
                        .args
                        .first()
                        .map(|list| {
                            list.items()
                                .iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    for name in names {
                        self.watch(&name);
                    }
                }
                Pending::Properties { name } => {
                    let clock = self.tick();
                    if let Some(player) = self.players.iter_mut().find(|p| p.name == name) {
                        player.owner.clone_from(&message.sender);
                        if let Some(props) = message.args.first() {
                            apply(player, props, clock);
                        }
                    }
                }
            }
            return;
        }
        if message.is_signal("org.freedesktop.DBus", "NameOwnerChanged") {
            let arg = |i: usize| message.args.get(i).and_then(Value::as_str).unwrap_or("");
            let (name, new_owner) = (arg(0), arg(2));
            if new_owner.is_empty() {
                self.players.retain(|p| p.name != name);
            } else {
                self.players.retain(|p| p.name != name);
                self.watch(name);
            }
            return;
        }
        if message.is_signal("org.freedesktop.DBus.Properties", "PropertiesChanged")
            && message.path == PATH
        {
            let clock = self.tick();
            if let Some(player) = self
                .players
                .iter_mut()
                .find(|p| !p.owner.is_empty() && p.owner == message.sender)
                && let Some(props) = message.args.get(1)
            {
                apply(player, props, clock);
            }
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }
}

/// Applies a `PropertiesChanged` or `GetAll` dictionary to `player`.
fn apply(player: &mut Player, props: &Value, clock: u64) {
    for (key, value) in props.entries() {
        let value = value.unvariant();
        match key.as_str().unwrap_or("") {
            "Identity" => {
                if let Some(text) = value.as_str().filter(|t| !t.is_empty()) {
                    player.identity = bounded(text);
                }
            }
            "PlaybackStatus" => {
                let status = match value.as_str() {
                    Some("Playing") => Status::Playing,
                    Some("Paused") => Status::Paused,
                    _ => Status::Stopped,
                };
                if status == Status::Playing && player.status != Status::Playing {
                    player.played = clock;
                }
                player.status = status;
            }
            "Metadata" => {
                player.title = value
                    .get("xesam:title")
                    .and_then(|v| v.unvariant().as_str())
                    .map(bounded)
                    .unwrap_or_default();
                player.artist = value
                    .get("xesam:artist")
                    .map(|v| {
                        let v = v.unvariant();
                        v.as_str().map(bounded).unwrap_or_else(|| {
                            let names: Vec<&str> =
                                v.items().iter().filter_map(Value::as_str).collect();
                            bounded(&names.join(", "))
                        })
                    })
                    .unwrap_or_default();
            }
            "CanGoNext" => player.can_next = value.as_bool().unwrap_or(false),
            "CanGoPrevious" => player.can_previous = value.as_bool().unwrap_or(false),
            "CanControl" => player.can_control = value.as_bool().unwrap_or(false),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_metadata_and_status() {
        let mut player = Player::default();
        let metadata = Value::properties([
            ("xesam:title", Value::str("Song")),
            (
                "xesam:artist",
                Value::Array {
                    item: "s".into(),
                    items: vec![Value::str("A"), Value::str("B")],
                },
            ),
        ]);
        let props = Value::properties([
            ("Metadata", metadata),
            ("PlaybackStatus", Value::str("Playing")),
            ("CanControl", Value::Bool(true)),
            ("CanGoNext", Value::Bool(true)),
        ]);
        apply(&mut player, &props, 5);
        assert_eq!(player.line(), "Song — A, B");
        assert_eq!(player.status, Status::Playing);
        assert_eq!(player.played, 5);
        assert!(player.can_control && player.can_next && !player.can_previous);
        assert_eq!(Command::from_key(164), Some(Command::PlayPause));
        assert_eq!(Command::from_key(1), None);
    }
}
