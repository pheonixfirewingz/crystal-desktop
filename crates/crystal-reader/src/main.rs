//! `crystal-reader`: Crystal's screen reader.
//!
//! The compositor spawns it from the root-owned install when
//! `accessibility.screen_reader` is on, with a pre-connected socket as
//! descriptor 3 (`plan/accessibility.md`). It follows the focused
//! window over `crystal_a11y_consumer_v1`, speaks focus moves, edits, state
//! changes, and live regions, and answers the Super+Alt commands the
//! compositor forwards: the review cursor (drawn as a ring by the
//! compositor), the rotor, the item chooser, touch exploration, hints, and
//! the screen curtain. It blocks in one poll on the compositor connection
//! and the speech backend, with no timeout: an idle desktop wakes it never.

mod review;
mod rotor;
mod speech;

use crystal_sys::fd::AsFd;
use crystal_sys::poll::PollFd;
use crystal_wayland::a11y::wire::{
    CONSUMER_EVT_CHANGED, CONSUMER_EVT_COMMAND, CONSUMER_EVT_DENIED, CONSUMER_EVT_EXPLORE,
    CONSUMER_EVT_FOCUS, CONSUMER_EVT_KEY, CONSUMER_EVT_KEYS_ENDED, CONSUMER_EVT_RESULT,
    CONSUMER_EVT_SNAPSHOT, CONSUMER_EVT_WINDOW, CONSUMER_EVT_WINDOW_REMOVED,
    CONSUMER_REQ_CAPTURE_KEYS, CONSUMER_REQ_CURTAIN, CONSUMER_REQ_HELLO, CONSUMER_REQ_HIGHLIGHT,
    CONSUMER_REQ_PERFORM, CONSUMER_REQ_SNAPSHOT, CONSUMER_REQ_SUBSCRIBE, CONSUMER_VERSION,
    KIND_SCREEN_READER, join, split,
};
use crystal_wayland::a11y::{self, MAX_SNAPSHOT_BYTES};
use crystal_wayland::{Arguments, Connection, Message, Reader as Args};
use review::{ChooserKey, Echo, Output, Reader};
use speech::{Speaker, Voice, VoiceKind};
use std::fs::File;
use std::io;

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const CONSUMER: u32 = 4;

const DISPLAY_REQ_SYNC: u16 = 0;
const DISPLAY_REQ_GET_REGISTRY: u16 = 1;
const DISPLAY_EVT_ERROR: u16 = 0;
const REGISTRY_REQ_BIND: u16 = 0;
const REGISTRY_EVT_GLOBAL: u16 = 0;
const CALLBACK_EVT_DONE: u16 = 0;

fn main() {
    let _ = crystal_sys::process::return_large_allocations();
    let taken = crystal_sys::net::take_a11y_consumer();
    let stream = match taken {
        Ok((stream, kind)) if kind == "screen_reader" => stream,
        Ok((_, kind)) => {
            eprintln!("crystal-reader: spawned as {kind}, not as the screen reader");
            std::process::exit(2);
        }
        Err(error) => {
            eprintln!(
                "crystal-reader: start it by turning on the screen reader in Settings \
                 or with Super+Ctrl+Enter ({error})"
            );
            std::process::exit(2);
        }
    };
    if let Err(error) = run(Connection::from_stream(stream).unwrap_or_else(|error| {
        eprintln!("crystal-reader: {error}");
        std::process::exit(1);
    })) && error.kind() != io::ErrorKind::UnexpectedEof
    {
        eprintln!("crystal-reader: {error}");
        std::process::exit(1);
    }
}

fn run(mut connection: Connection) -> io::Result<()> {
    bind_consumer(&mut connection)?;
    connection.send(
        CONSUMER,
        CONSUMER_REQ_HELLO,
        Arguments::new().uint(KIND_SCREEN_READER),
    )?;
    let user = std::env::var("USER").ok();
    let config_path = crystal_config::config_path().ok();
    let settings = config_path
        .as_deref()
        .map(read_settings)
        .unwrap_or_default();
    // The watcher only wakes the reader when the config directory changes.
    let mut watcher = config_path
        .as_deref()
        .and_then(|path| crystal_config::ConfigWatcher::new(path).ok());
    let mut speaker = Speaker::new(user.as_deref(), voice_language(), settings.voice);
    let mut reader = Reader::new();
    reader.set_echo(settings.echo);
    reader.set_hints(settings.hints);
    let mut applied = settings;
    let mut io = Io {
        highlight: None,
        keys: None,
        config_path: config_path.clone(),
    };
    let start = reader.start();
    carry_out(&mut connection, &mut speaker, &mut io, start)?;
    loop {
        while connection.has_buffered_message() {
            let message = connection.receive()?;
            let outputs = dispatch(&mut reader, &mut io, message)?;
            carry_out(&mut connection, &mut speaker, &mut io, outputs)?;
            sync_highlight(&mut connection, &reader, &mut io)?;
        }
        let (connection_ready, config_ready, speech_ready) = {
            let mut fds = vec![PollFd::readable(connection.as_fd())];
            let config_at = watcher.as_ref().map(|watcher| {
                fds.push(PollFd::readable(watcher.as_fd()));
                fds.len() - 1
            });
            let speech_at = speaker.poll_fd().map(|fd| {
                fds.push(PollFd::readable(fd));
                fds.len() - 1
            });
            crystal_sys::poll::wait(&mut fds, None)?;
            let ready = |at: Option<usize>| at.is_some_and(|at| fds[at].is_ready());
            (fds[0].is_ready(), ready(config_at), ready(speech_at))
        };
        if speech_ready {
            speaker.ready();
        }
        if config_ready
            && let Some(watcher) = watcher.as_mut()
            && watcher.changed().unwrap_or(false)
            && let Some(path) = config_path.as_deref()
        {
            let settings = read_settings(path);
            if settings != applied {
                speaker.set_voice(settings.voice);
                reader.set_echo(settings.echo);
                reader.set_hints(settings.hints);
                applied = settings;
            }
        }
        if connection_ready {
            let message = connection.receive()?;
            let outputs = dispatch(&mut reader, &mut io, message)?;
            carry_out(&mut connection, &mut speaker, &mut io, outputs)?;
            sync_highlight(&mut connection, &reader, &mut io)?;
        }
    }
}

/// What the event loop keeps besides the reader: the ring last drawn, and
/// the keymap while the item chooser has the keyboard.
struct Io {
    highlight: Option<(u64, (i32, i32, u32, u32))>,
    /// Built when the chooser opens and dropped when it closes, so the
    /// keymap costs nothing the rest of the time.
    keys: Option<crystal_sys::xkb::State>,
    config_path: Option<std::path::PathBuf>,
}

/// Moves the cursor ring when the cursor (or its item) moved.
fn sync_highlight(connection: &mut Connection, reader: &Reader, io: &mut Io) -> io::Result<()> {
    let highlight = reader.highlight();
    if highlight == io.highlight {
        return Ok(());
    }
    io.highlight = highlight;
    let (window, (x, y, width, height)) = highlight.unwrap_or((0, (0, 0, 0, 0)));
    let (lo, hi) = split(window);
    connection.send(
        CONSUMER,
        CONSUMER_REQ_HIGHLIGHT,
        Arguments::new()
            .uint(lo)
            .uint(hi)
            .int(x)
            .int(y)
            .uint(width)
            .uint(height),
    )
}

/// The keyboard layout Settings chose, for typing into the item chooser.
fn chooser_keymap(path: Option<&std::path::Path>) -> Option<crystal_sys::xkb::State> {
    let config = path
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| crystal_config::Config::parse(&bytes).ok())
        .unwrap_or_default();
    let names = crystal_sys::xkb::RuleNames {
        rules: None,
        model: None,
        layout: (!config.keyboard_layout.is_empty()).then_some(config.keyboard_layout.as_str()),
        variant: (!config.keyboard_variant.is_empty()).then_some(config.keyboard_variant.as_str()),
        options: (!config.keyboard_options.is_empty()).then_some(config.keyboard_options.as_str()),
    };
    crystal_sys::xkb::Keymap::from_names(&names)
        .and_then(|keymap| keymap.new_state())
        .ok()
}

/// A captured key as the chooser sees it: editing keys by code, anything
/// else as the text the layout gives it.
fn chooser_key(keys: &mut crystal_sys::xkb::State, key: u32, pressed: bool) -> Option<ChooserKey> {
    let text = pressed.then(|| keys.key_utf8(key)).flatten();
    keys.update_key(key, pressed);
    if !pressed {
        return None;
    }
    Some(match key {
        1 => ChooserKey::Escape,
        28 | 96 => ChooserKey::Enter,
        14 => ChooserKey::Backspace,
        103 => ChooserKey::Up,
        108 => ChooserKey::Down,
        _ => ChooserKey::Text(text.filter(|text| text.chars().all(|c| !c.is_control()))?),
    })
}

/// The reader's preferences (Refract › Accessibility).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    voice: Voice,
    echo: Echo,
    hints: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            voice: Voice::default(),
            echo: Echo::default(),
            hints: true,
        }
    }
}

/// Reads the preferences; an unreadable or invalid file means defaults.
fn read_settings(path: &std::path::Path) -> Settings {
    let Ok(config) = std::fs::read(path)
        .map_err(|_| ())
        .and_then(|bytes| crystal_config::Config::parse(&bytes).map_err(|_| ()))
    else {
        return Settings::default();
    };
    settings_from(&config)
}

fn settings_from(config: &crystal_config::Config) -> Settings {
    Settings {
        voice: Voice {
            rate: crystal_config::reader_rate(config.preference("reader_rate", "Normal")),
            kind: VoiceKind::from_choice(config.preference("reader_voice", "Default")),
        },
        echo: Echo::from_choice(config.preference("reader_echo", "Characters")),
        hints: config.preference("reader_hints", "on") == "on",
    }
}

/// Binds `crystal_a11y_consumer_v1`, which the compositor offers only on
/// this connection. A `wl_display.sync` bounds the wait for the globals.
fn bind_consumer(connection: &mut Connection) -> io::Result<()> {
    connection.send(
        DISPLAY,
        DISPLAY_REQ_GET_REGISTRY,
        Arguments::new().new_id(REGISTRY),
    )?;
    connection.send(DISPLAY, DISPLAY_REQ_SYNC, Arguments::new().new_id(SYNC))?;
    let mut global = None;
    loop {
        let message = connection.receive()?;
        match (message.sender_id, message.opcode) {
            (REGISTRY, REGISTRY_EVT_GLOBAL) => {
                let mut args = Args::new(&message.body);
                let name = args.uint()?;
                let interface = args.string()?;
                let version = args.uint()?;
                if interface == "crystal_a11y_consumer_v1" && version >= CONSUMER_VERSION {
                    global = Some(name);
                }
            }
            (SYNC, CALLBACK_EVT_DONE) => break,
            (DISPLAY, DISPLAY_EVT_ERROR) => return Err(display_error(&message)),
            _ => {}
        }
    }
    let name = global.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "the compositor offers no crystal_a11y_consumer_v1 here",
        )
    })?;
    connection.send(
        REGISTRY,
        REGISTRY_REQ_BIND,
        Arguments::new()
            .uint(name)
            .string("crystal_a11y_consumer_v1")
            .uint(CONSUMER_VERSION)
            .new_id(CONSUMER),
    )?;
    connection.register_interface(CONSUMER, "crystal_a11y_consumer_v1");
    connection.register_fd_event(CONSUMER, CONSUMER_EVT_SNAPSHOT, 1);
    Ok(())
}

fn display_error(message: &Message) -> io::Error {
    let mut args = Args::new(&message.body);
    let detail = (|| -> io::Result<String> {
        let object = args.uint()?;
        let code = args.uint()?;
        Ok(format!("object {object} code {code}: {}", args.string()?))
    })()
    .unwrap_or_else(|_| "malformed error".into());
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("protocol error: {detail}"),
    )
}

/// Turns one compositor event into the reader's outputs.
fn dispatch(reader: &mut Reader, io: &mut Io, message: Message) -> io::Result<Vec<Output>> {
    if message.sender_id == DISPLAY {
        if message.opcode == DISPLAY_EVT_ERROR {
            return Err(display_error(&message));
        }
        return Ok(Vec::new());
    }
    if message.sender_id != CONSUMER {
        return Ok(Vec::new());
    }
    let mut args = Args::new(&message.body);
    let window = |args: &mut Args| -> io::Result<u64> { Ok(join(args.uint()?, args.uint()?)) };
    Ok(match message.opcode {
        CONSUMER_EVT_WINDOW => {
            let id = window(&mut args)?;
            let app_id = args.string()?;
            let title = args.string()?;
            let trusted = args.uint()? != 0;
            let focused = args.uint()? != 0;
            reader.window(id, app_id, title, trusted, focused)
        }
        CONSUMER_EVT_WINDOW_REMOVED => reader.window_removed(window(&mut args)?),
        CONSUMER_EVT_FOCUS => reader.focus(window(&mut args)?),
        CONSUMER_EVT_SNAPSHOT => {
            let serial = args.uint()?;
            let size = args.uint()? as usize;
            let snapshot = message
                .fds
                .into_iter()
                .next()
                .and_then(|fd| read_snapshot(&File::from(fd), size));
            reader.snapshot(serial, snapshot)
        }
        CONSUMER_EVT_CHANGED => reader.changed(window(&mut args)?),
        CONSUMER_EVT_RESULT => {
            let serial = args.uint()?;
            reader.result(serial, args.uint()?)
        }
        CONSUMER_EVT_DENIED => reader.denied(window(&mut args)?),
        CONSUMER_EVT_COMMAND => reader.command(args.uint()?),
        CONSUMER_EVT_EXPLORE => {
            let id = window(&mut args)?;
            let x = args.int()?;
            reader.explore(id, x, args.int()?)
        }
        CONSUMER_EVT_KEY => {
            let key = args.uint()?;
            let pressed = args.uint()? != 0;
            match io
                .keys
                .as_mut()
                .and_then(|keys| chooser_key(keys, key, pressed))
            {
                Some(key) => reader.chooser_key(key),
                None => Vec::new(),
            }
        }
        CONSUMER_EVT_KEYS_ENDED => {
            io.keys = None;
            reader.keys_ended()
        }
        _ => Vec::new(),
    })
}

/// Reads a snapshot the compositor rebuilt: sealed, bounded, positioned
/// reads, never a mapping, and strictly decoded.
fn read_snapshot(file: &File, size: usize) -> Option<a11y::A11ySnapshot> {
    let bytes = crystal_sys::shm::read_sealed(file, size, MAX_SNAPSHOT_BYTES).ok()?;
    a11y::decode(&bytes).ok()
}

fn carry_out(
    connection: &mut Connection,
    speaker: &mut Speaker,
    io: &mut Io,
    outputs: Vec<Output>,
) -> io::Result<()> {
    for output in outputs {
        match output {
            Output::Curtain(on) => {
                connection.send(
                    CONSUMER,
                    CONSUMER_REQ_CURTAIN,
                    Arguments::new().uint(u32::from(on)),
                )?;
            }
            Output::CaptureKeys(on) => {
                io.keys = if on {
                    chooser_keymap(io.config_path.as_deref())
                } else {
                    None
                };
                connection.send(
                    CONSUMER,
                    CONSUMER_REQ_CAPTURE_KEYS,
                    Arguments::new().uint(u32::from(on)),
                )?;
            }
            Output::Speak { text, priority } => speaker.speak(&text, priority),
            Output::Stop => speaker.stop(),
            Output::Subscribe { window, on } => {
                let (lo, hi) = split(window);
                connection.send(
                    CONSUMER,
                    CONSUMER_REQ_SUBSCRIBE,
                    Arguments::new().uint(lo).uint(hi).uint(u32::from(on)),
                )?;
            }
            Output::Snapshot { serial, window } => {
                let (lo, hi) = split(window);
                connection.send(
                    CONSUMER,
                    CONSUMER_REQ_SNAPSHOT,
                    Arguments::new().uint(serial).uint(lo).uint(hi),
                )?;
            }
            Output::Perform {
                serial,
                window,
                node,
                generation,
                action,
            } => {
                let (window_lo, window_hi) = split(window);
                let (node_lo, node_hi) = split(node);
                let (generation_lo, generation_hi) = split(generation);
                connection.send(
                    CONSUMER,
                    CONSUMER_REQ_PERFORM,
                    Arguments::new()
                        .uint(serial)
                        .uint(window_lo)
                        .uint(window_hi)
                        .uint(node_lo)
                        .uint(node_hi)
                        .uint(generation_lo)
                        .uint(generation_hi)
                        .uint(action.to_wire())
                        .string(""),
                )?;
            }
        }
    }
    Ok(())
}

/// An espeak-ng voice from the locale: `en_GB.UTF-8` → `en-gb`.
fn voice_language() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .and_then(|locale| voice_from_locale(&locale))
}

fn voice_from_locale(locale: &str) -> Option<String> {
    let base = locale.split(['.', '@']).next()?;
    if base == "C" || base == "POSIX" || base.is_empty() {
        return None;
    }
    let voice = base.replace('_', "-").to_ascii_lowercase();
    voice
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        .then_some(voice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_from_the_preferences() {
        let mut config = crystal_config::Config::defaults_for_locale(None);
        assert_eq!(settings_from(&config), Settings::default());
        for (key, value) in [
            ("reader_rate", "Fast"),
            ("reader_voice", "Female"),
            ("reader_echo", "Words"),
        ] {
            config.preferences.insert(key.into(), value.into());
        }
        assert_eq!(
            settings_from(&config),
            Settings {
                voice: Voice {
                    rate: 40,
                    kind: VoiceKind::Female
                },
                echo: Echo::Words,
                hints: true,
            }
        );
    }

    #[test]
    fn voices_come_from_the_locale() {
        assert_eq!(voice_from_locale("en_GB.UTF-8").as_deref(), Some("en-gb"));
        assert_eq!(voice_from_locale("pt_BR").as_deref(), Some("pt-br"));
        assert_eq!(voice_from_locale("de_DE@euro").as_deref(), Some("de-de"));
        assert_eq!(voice_from_locale("C.UTF-8"), None);
        assert_eq!(voice_from_locale("POSIX"), None);
    }
}
