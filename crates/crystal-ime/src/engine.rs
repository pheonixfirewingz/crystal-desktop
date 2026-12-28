//! Input method engines on the session bus: Fcitx5's input context
//! interface and IBus's portal. Both run where the user installed and
//! configured them; `crystal-ime` only relays keys to them and draws what
//! they answer (inline preedit through the app, candidates in its popup).
//!
//! Keys go only to a checked owner: the process that owns the engine's
//! well-known name must run the engine's own binary from a root-owned
//! install (as `crystal-capture` checks `xdg-desktop-portal`), and every
//! call is addressed to that owner's unique name, so a process that takes
//! the name first, or later, never receives a key.
//!
//! Calls are sent without waiting; a key's answer comes back through
//! [`Engine::read`] as [`Reply::Key`] with the serial [`Engine::process_key`]
//! returned.

use crystal_sys::fd::BorrowedFd;
use crystal_ui::dbus::{Bus, BusKind, Message, Value};
use std::io;
use std::path::Path;
use std::time::Duration;

pub use crate::fcitx::Fcitx;
pub use crate::ibus::Ibus;

/// Text the engine shows in the app at the cursor, with the cursor (or
/// selection) inside it as byte offsets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preedit {
    pub text: String,
    pub cursor: Option<(usize, usize)>,
}

/// The candidates to choose from, one page of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Candidates {
    /// (label, text) pairs; the label is the key that picks it.
    pub items: Vec<(String, String)>,
    pub selected: Option<usize>,
    /// Text the engine shows above the list (what was typed, a hint).
    pub aux: String,
    pub has_previous: bool,
    pub has_next: bool,
}

/// Something an engine said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Commit(String),
    Preedit(Preedit),
    /// `None` hides the list.
    Candidates(Option<Candidates>),
    /// Delete `length` characters starting `offset` characters from the
    /// cursor (negative: before it).
    DeleteSurrounding {
        offset: i32,
        length: u32,
    },
    /// A key the engine passes back to the app.
    Forward {
        keysym: u32,
        state: u32,
        release: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// The answer to [`Engine::process_key`].
    Key {
        serial: u32,
        handled: bool,
    },
    Event(Event),
    /// The engine appeared or went away on the bus; its input context was
    /// remade, so the caller sends focus and state again.
    Restarted,
}

/// The text field's kind, from `zwp_text_input_v3.content_type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContentType {
    pub hint: u32,
    pub purpose: u32,
}

// zwp_text_input_v3 content hints and purposes.
pub const HINT_COMPLETION: u32 = 0x1;
pub const HINT_SPELLCHECK: u32 = 0x2;
pub const HINT_AUTO_CAPITALIZATION: u32 = 0x4;
pub const HINT_LOWERCASE: u32 = 0x8;
pub const HINT_UPPERCASE: u32 = 0x10;
pub const HINT_TITLECASE: u32 = 0x20;
pub const HINT_HIDDEN_TEXT: u32 = 0x40;
pub const HINT_SENSITIVE_DATA: u32 = 0x80;
pub const HINT_MULTILINE: u32 = 0x200;
pub const PURPOSE_ALPHA: u32 = 1;
pub const PURPOSE_DIGITS: u32 = 2;
pub const PURPOSE_NUMBER: u32 = 3;
pub const PURPOSE_PHONE: u32 = 4;
pub const PURPOSE_URL: u32 = 5;
pub const PURPOSE_EMAIL: u32 = 6;
pub const PURPOSE_NAME: u32 = 7;
pub const PURPOSE_PASSWORD: u32 = 8;
pub const PURPOSE_PIN: u32 = 9;
pub const PURPOSE_DATE: u32 = 10;
pub const PURPOSE_TIME: u32 = 11;
pub const PURPOSE_DATETIME: u32 = 12;
pub const PURPOSE_TERMINAL: u32 = 13;

/// Direction to page through engine candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageDirection {
    Previous,
    Next,
}

/// One engine's input context.
pub trait Engine {
    /// The session bus connection to poll.
    fn bus(&self) -> &Bus;
    fn focus_in(&mut self) -> io::Result<()>;
    fn focus_out(&mut self) -> io::Result<()>;
    fn reset(&mut self) -> io::Result<()>;
    /// Text around the cursor; offsets in bytes.
    fn set_surrounding(&mut self, text: &str, cursor: usize, anchor: usize) -> io::Result<()>;
    fn set_content_type(&mut self, content: ContentType) -> io::Result<()>;
    /// Sends a key; its answer comes back as [`Reply::Key`] with the
    /// returned serial. `keycode` is the evdev code; `state` the X
    /// modifier mask.
    fn process_key(
        &mut self,
        keysym: u32,
        keycode: u32,
        state: u32,
        release: bool,
    ) -> io::Result<u32>;
    /// Picks candidate `index` of the shown page.
    fn select_candidate(&mut self, index: usize) -> io::Result<()>;
    /// Shows the previous or next page of candidates.
    fn page(&mut self, direction: PageDirection) -> io::Result<()>;
    /// Reads what the bus holds now.
    fn read(&mut self) -> io::Result<Vec<Reply>>;
    /// Serves X11 apps on `display` (`:N`) through the engine's XIM
    /// server, which `XMODIFIERS` names.
    fn serve_x11(&mut self, display: &str) -> io::Result<()>;
    /// Descriptor that turns readable when a helper child exits, if any.
    fn child_fd(&self) -> Option<BorrowedFd<'_>> {
        None
    }
    /// Reaps any exited helper child.
    fn reap(&mut self) {}
}

/// Connects to `engine` (`fcitx5` or `ibus`) on the session bus.
pub fn open(engine: &str) -> io::Result<Box<dyn Engine>> {
    match engine {
        "fcitx5" => Ok(Box::new(Fcitx::open()?)),
        "ibus" => Ok(Box::new(Ibus::open()?)),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown engine {other}"),
        )),
    }
}

/// `offset` clamped to `text.len()` and rounded down to a UTF-8 boundary.
fn floor_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The character count of `text` up to byte `offset` (clamped to a
/// boundary below it).
pub fn chars_before(text: &str, offset: usize) -> u32 {
    let offset = floor_char_boundary(text, offset);
    text[..offset].chars().count() as u32
}

/// The byte offset of character `index` of `text` (its end when past it).
pub fn byte_of_char(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

/// Turns a character-based deletion around the cursor into the byte
/// lengths `zwp_input_method_v2.delete_surrounding_text` takes, using the
/// surrounding text the app last sent. Only deletions that touch the
/// cursor can be expressed; others give `None`.
pub fn delete_bytes(
    surrounding: Option<(&str, usize)>,
    offset: i32,
    length: u32,
) -> Option<(u32, u32)> {
    let (before_chars, after_chars) = if offset <= 0 {
        let before = offset.unsigned_abs();
        if length < before {
            return None;
        }
        (before, length - before)
    } else {
        return None;
    };
    let Some((text, cursor)) = surrounding else {
        // Without the text, assume one byte per character (ASCII).
        return Some((before_chars, after_chars));
    };
    let cursor = floor_char_boundary(text, cursor);
    let before_text = &text[..cursor];
    let start = before_text
        .char_indices()
        .rev()
        .nth(before_chars.saturating_sub(1) as usize)
        .map_or(0, |(byte, _)| byte);
    let before = if before_chars == 0 { 0 } else { cursor - start };
    let after_text = &text[cursor..];
    let after = byte_of_char(after_text, after_chars as usize);
    Some((before as u32, after as u32))
}

/// A session bus that hears `service` come and go, and the signals of its
/// input contexts (`context_interface`).
pub fn engine_bus(service: &str, context_interface: &str) -> io::Result<Bus> {
    let mut bus = Bus::open(BusKind::Session)?;
    bus.add_match(&format!(
        "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{service}'"
    ))?;
    bus.add_match(&format!(
        "type='signal',sender='{service}',interface='{context_interface}'"
    ))?;
    Ok(bus)
}

/// Whether process `pid` runs one of `binaries` (file names) from a
/// root-owned install.
fn runs_trusted_binary(pid: u32, binaries: &[&str]) -> bool {
    let Some(exe) = crystal_sys::process::launch_origin(pid).executable else {
        return false;
    };
    trusted_executable(Path::new(&exe), binaries)
}

/// Whether `exe` is named one of `binaries` and installed root-owned.
fn trusted_executable(exe: &Path, binaries: &[&str]) -> bool {
    exe.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| binaries.contains(&name))
        && crystal_sys::fs::root_owned_file(exe).is_ok()
}

fn bus_daemon_call(bus: &mut Bus, member: &str, args: &[Value], wait: Duration) -> Option<Message> {
    bus.call_wait(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        member,
        args,
        wait,
    )
    .ok()
}

/// Whether the connection `unique` (a unique bus name) belongs to a
/// process running one of `binaries` from a root-owned install. Logs a
/// refusal.
pub fn owner_is_trusted(bus: &mut Bus, unique: &str, binaries: &[&str]) -> bool {
    let trusted = bus_daemon_call(
        bus,
        "GetConnectionUnixProcessID",
        &[Value::str(unique)],
        Duration::from_secs(2),
    )
    .and_then(|reply| reply.args.first().and_then(Value::as_u32))
    .is_some_and(|pid| runs_trusted_binary(pid, binaries));
    if !trusted {
        eprintln!(
            "crystal-ime: not sending keys to {unique}: it is not a root-owned {}",
            binaries.join(" or ")
        );
    }
    trusted
}

/// The unique name of `service`'s owner when it is trusted (see
/// [`owner_is_trusted`]). With `activate`, a service nobody owns is
/// started through D-Bus activation first (the bus daemon runs the
/// installed service file, never a peer's choice).
pub fn trusted_owner(
    bus: &mut Bus,
    service: &str,
    binaries: &[&str],
    activate: bool,
) -> Option<String> {
    let owner = |bus: &mut Bus| {
        bus_daemon_call(
            bus,
            "GetNameOwner",
            &[Value::str(service)],
            Duration::from_secs(2),
        )
        .and_then(|reply| {
            reply
                .args
                .first()
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    };
    let unique = match owner(bus) {
        Some(unique) => unique,
        None if activate => {
            bus_daemon_call(
                bus,
                "StartServiceByName",
                &[Value::str(service), Value::U32(0)],
                Duration::from_secs(5),
            )?;
            owner(bus)?
        }
        None => return None,
    };
    owner_is_trusted(bus, &unique, binaries).then_some(unique)
}

/// The new owner a `NameOwnerChanged` names, when trusted; `None` when
/// the name was released or the new owner is not trusted.
pub fn changed_owner(bus: &mut Bus, message: &Message, binaries: &[&str]) -> Option<String> {
    let new_owner = message.args.get(2).and_then(Value::as_str)?;
    if new_owner.is_empty() {
        return None;
    }
    let new_owner = new_owner.to_owned();
    owner_is_trusted(bus, &new_owner, binaries).then_some(new_owner)
}

/// The object path a `CreateInputContext` reply names.
pub fn context_path(reply: &Message) -> io::Result<String> {
    reply
        .args
        .first()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no input context path"))
}

/// Why a key cannot be sent while `engine` has no input context.
pub fn not_running(engine: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        format!("{engine} is not running"),
    )
}

/// Sends `member` to the input context at `path` of `owner` without
/// waiting; does nothing while either is unknown.
pub fn context_call(
    bus: &mut Bus,
    owner: Option<&str>,
    path: Option<&str>,
    interface: &str,
    member: &str,
    args: &[Value],
) -> io::Result<()> {
    let (Some(owner), Some(path)) = (owner, path) else {
        return Ok(());
    };
    bus.call_no_reply(owner, path, interface, member, args)
}

/// Sends `ProcessKeyEvent` with the engine's own `args` encoding and
/// returns the call's serial; fails while `engine` has no input context.
pub fn send_key(
    bus: &mut Bus,
    owner: Option<&str>,
    path: Option<&str>,
    interface: &str,
    engine: &str,
    args: &[Value],
) -> io::Result<u32> {
    let (Some(owner), Some(path)) = (owner, path) else {
        return Err(not_running(engine));
    };
    bus.call(owner, path, interface, "ProcessKeyEvent", args)
}

/// Whether `message` is the `NameOwnerChanged` for `name`.
pub fn owner_changed(message: &Message, name: &str) -> bool {
    message.is_signal("org.freedesktop.DBus", "NameOwnerChanged")
        && message.args.first().and_then(|a| a.as_str()) == Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_root_owned_engine_binaries_are_trusted() {
        // `/usr/bin/env` is root-owned on every host this runs on.
        assert!(trusted_executable(Path::new("/usr/bin/env"), &["env"]));
        assert!(!trusted_executable(Path::new("/usr/bin/env"), &["fcitx5"]));
        let own = std::env::current_exe().unwrap();
        let name = own.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(
            !trusted_executable(&own, &[name.as_str()]),
            "a user-owned build is not trusted"
        );
    }

    #[test]
    fn character_offsets_convert_to_bytes() {
        let text = "aé日b";
        assert_eq!(chars_before(text, 0), 0);
        assert_eq!(chars_before(text, 3), 2);
        assert_eq!(chars_before(text, 4), 2);
        assert_eq!(chars_before(text, 6), 3);
        assert_eq!(byte_of_char(text, 2), 3);
        assert_eq!(byte_of_char(text, 9), text.len());
    }

    #[test]
    fn deletions_around_the_cursor_become_byte_lengths() {
        let text = "aé日b";
        // Cursor after 日 (byte 6): delete 日 and é.
        assert_eq!(delete_bytes(Some((text, 6)), -2, 2), Some((5, 0)));
        // One before and one after the cursor.
        assert_eq!(delete_bytes(Some((text, 6)), -1, 2), Some((3, 1)));
        // Only after the cursor.
        assert_eq!(delete_bytes(Some((text, 1)), 0, 2), Some((0, 5)));
        // Not touching the cursor.
        assert_eq!(delete_bytes(Some((text, 1)), 1, 1), None);
        assert_eq!(delete_bytes(Some((text, 6)), -3, 1), None);
        // Without text: one byte per character.
        assert_eq!(delete_bytes(None, -2, 3), Some((2, 1)));
        // Mid-codepoint cursor rounds down safely instead of panicking.
        assert_eq!(delete_bytes(Some((text, 2)), -1, 1), Some((1, 0)));
    }
}
