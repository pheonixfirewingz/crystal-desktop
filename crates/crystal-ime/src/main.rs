//! `crystal-ime`: Crystal's input method. The compositor starts it and
//! gives it the only `zwp_input_method_v2` (and the virtual keyboard it
//! passes unused keys back through).
//!
//! ```text
//! crystal-ime --engine=fcitx5|ibus|none [--picker]
//! ```
//!
//! With an engine it relays the keys typed into the active text field to
//! Fcitx5 or IBus on the session bus, shows their composition inline in
//! the app, and draws their candidates in a popup at the text cursor. Each
//! `p` line on standard input (from the compositor, for `Super+.`) opens
//! the emoji and symbol picker in that popup. Started with `--picker` and
//! no engine, it exits when the picker closes.
//!
//! It sleeps in one poll on its Wayland connection, the session bus, and
//! standard input; the only timers are a key's answer deadline and key
//! repeat while a key is held.

mod emoji;
mod engine;
mod fcitx;
mod ibus;
mod keys;
mod render;
mod ui;
mod wl;

use crystal_sys::fd::AsFd;
use crystal_sys::poll::PollFd;
use engine::{Candidates, ContentType, Engine, Event, Preedit, Reply};
use keys::{Decided, KeyQueue, Keyboard, Repeat};
use render::Renderer;
use std::io::{self, Read};
use std::process::ExitCode;
use std::time::Instant;
use ui::{Msg, Picker, PickerAction};
use wl::{Wl, WlEvent};

/// The text input's state, double-buffered until `done`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Field {
    surrounding: Option<(String, usize, usize)>,
    content: ContentType,
}

struct Ime {
    wl: Wl,
    engine: Option<Box<dyn Engine>>,
    /// Started for one pick: exit when the picker closes.
    picker_only: bool,
    keyboard: Keyboard,
    keymap: Option<String>,
    keys: KeyQueue,
    repeat: Repeat,
    /// Keys physically down: an engine's late answer never starts repeat
    /// for a key already released.
    held: std::collections::HashSet<u32>,
    active: bool,
    /// `activate` (true) or `deactivate` (false) before the next `done`.
    pending_active: Option<bool>,
    field: Field,
    pending_field: Field,
    /// `done` events received: the serial of each commit.
    done: u32,
    preedit: Preedit,
    candidates: Option<Candidates>,
    picker: Option<Picker>,
    /// The picker was asked for before a field was active.
    picker_wanted: bool,
    renderer: Renderer,
    /// The popup needs drawing once its buffer is free.
    dirty: bool,
    stdin_open: bool,
    /// A command line read in part.
    command: Vec<u8>,
    quit: bool,
}

impl Ime {
    fn engine_ready(&self) -> bool {
        self.engine.is_some()
    }

    fn handle_wayland(&mut self, event: WlEvent, now: Instant) -> io::Result<()> {
        match event {
            WlEvent::Activate => {
                self.pending_active = Some(true);
                self.pending_field = Field::default();
            }
            WlEvent::Deactivate => self.pending_active = Some(false),
            WlEvent::Surrounding {
                text,
                cursor,
                anchor,
            } => {
                let (cursor, anchor) = (cursor as usize, anchor as usize);
                self.pending_field.surrounding = (text.is_char_boundary(cursor.min(text.len()))
                    && cursor <= text.len()
                    && anchor <= text.len())
                .then_some((text, cursor, anchor));
            }
            WlEvent::ContentType { hint, purpose } => {
                self.pending_field.content = ContentType { hint, purpose };
            }
            WlEvent::Done => self.done()?,
            WlEvent::Unavailable => {
                return Err(io::Error::other("another input method serves the seat"));
            }
            WlEvent::Keymap(text) => {
                self.keyboard.set_keymap(&text);
                if self.keymap.as_deref() != Some(text.as_str()) {
                    self.wl.set_forward_keymap(&text)?;
                    self.keymap = Some(text);
                }
            }
            WlEvent::Modifiers(modifiers) => self.keyboard.set_modifiers(modifiers),
            WlEvent::Repeat { rate, delay } => self.keyboard.repeat = (rate, delay),
            WlEvent::Key { key, pressed } => self.key(key, pressed, now, false)?,
            WlEvent::CursorRect { .. } => {}
            WlEvent::Theme(tokens) => {
                self.renderer.set_tokens(tokens);
                self.dirty |= self.wl.has_popup();
            }
            WlEvent::Scale(scale) => {
                self.renderer.set_scale(scale);
                self.dirty |= self.wl.has_popup();
            }
            WlEvent::PointerEnter { x, y } | WlEvent::PointerMotion { x, y } => {
                let messages = self.renderer.pointer_motion(x, y);
                self.messages(messages)?;
            }
            WlEvent::PointerLeave => {
                let messages = self.renderer.pointer_leave();
                self.messages(messages)?;
            }
            WlEvent::PointerButton { pressed } => {
                let messages = self.renderer.pointer_button(pressed);
                self.messages(messages)?;
            }
            WlEvent::PointerScroll { delta } => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.scroll(if delta > 0.0 { 1 } else { -1 });
                    self.dirty = true;
                }
            }
            WlEvent::BufferReleased => {}
        }
        if self.renderer.needs_redraw() {
            self.dirty = true;
        }
        Ok(())
    }

    /// Applies the state the compositor sent since the last `done`.
    fn done(&mut self) -> io::Result<()> {
        self.done = self.done.wrapping_add(1);
        match self.pending_active.take() {
            Some(true) => {
                self.active = true;
                self.field = Field::default();
                self.preedit = Preedit::default();
                self.candidates = None;
                if let Some(engine) = self.engine.as_mut() {
                    engine.focus_in()?;
                    self.wl.grab_keyboard()?;
                }
                if std::mem::take(&mut self.picker_wanted) {
                    self.open_picker()?;
                } else if let Some(picker) = self.picker.as_mut() {
                    // A free picker now types into the field.
                    picker.copies = false;
                    self.dirty = true;
                }
            }
            Some(false) => self.deactivate()?,
            None => {}
        }
        if !self.active {
            return Ok(());
        }
        let field = std::mem::take(&mut self.pending_field);
        if let Some(engine) = self.engine.as_mut() {
            if field.content != self.field.content || self.field == Field::default() {
                engine.set_content_type(field.content)?;
            }
            if let Some((text, cursor, anchor)) = field.surrounding.as_ref()
                && field.surrounding != self.field.surrounding
            {
                engine.set_surrounding(text, *cursor, *anchor)?;
            }
        }
        // Surrounding text is resent with every change; keep the last.
        self.pending_field = Field {
            surrounding: None,
            content: field.content,
        };
        self.field = field;
        Ok(())
    }

    fn deactivate(&mut self) -> io::Result<()> {
        self.active = false;
        self.preedit = Preedit::default();
        self.candidates = None;
        self.picker = None;
        self.repeat.stop(None);
        if let Some(engine) = self.engine.as_mut() {
            engine.focus_out()?;
            engine.reset()?;
        }
        self.keys.forward_all();
        self.flush_keys()?;
        if !self.engine_ready() {
            self.release_keyboard()?;
        }
        self.update_popup()?;
        if self.picker_only {
            self.quit = true;
        }
        Ok(())
    }

    /// Ends the grab; the app gets releases for keys it holds.
    fn release_keyboard(&mut self) -> io::Result<()> {
        // Their releases go elsewhere now.
        self.held.clear();
        for key in self.keys.release_forwarded() {
            self.wl.forward(key, false)?;
        }
        self.wl.release_keyboard()
    }

    /// A key from the grab (or a repeat of a kept one).
    fn key(&mut self, key: u32, pressed: bool, now: Instant, repeated: bool) -> io::Result<()> {
        if !pressed {
            self.held.remove(&key);
            self.repeat.stop(Some(key));
        } else if !repeated {
            self.held.insert(key);
            self.repeat.stop(None);
        }
        if self.picker.is_some() {
            if pressed {
                self.picker_key(key, now, repeated)?;
            } else {
                self.keys.release(key);
                self.flush_keys()?;
            }
            return Ok(());
        }
        let keysym = self.keyboard.keysym(key);
        let state = self.keyboard.x_state();
        let active = self.active;
        match self
            .engine
            .as_mut()
            .filter(|_| active)
            .map(|engine| engine.process_key(keysym, key, state, !pressed))
        {
            Some(Ok(serial)) if pressed => self.keys.press_waiting(key, serial, now),
            Some(Err(_)) | None if pressed => self.keys.press_decided(key, true),
            _ => self.keys.release(key),
        }
        self.flush_keys()
    }

    fn picker_key(&mut self, key: u32, now: Instant, repeated: bool) -> io::Result<()> {
        let keysym = self.keyboard.keysym(key);
        // Shortcuts (Control, Alt) are not typed into the search.
        let text = (!self.keyboard.shortcut_held())
            .then(|| self.keyboard.text(key))
            .flatten();
        let shift = self.keyboard.x_state() & 1 != 0;
        let Some(picker) = self.picker.as_mut() else {
            return Ok(());
        };
        let action = picker.key(keysym, text.as_deref(), shift);
        if !repeated && !keys::is_modifier(keysym) {
            self.repeat.start(key, &self.keyboard, now);
        }
        self.picker_action(action)
    }

    fn picker_action(&mut self, action: PickerAction) -> io::Result<()> {
        match action {
            PickerAction::None => Ok(()),
            PickerAction::Redraw => {
                self.dirty = true;
                Ok(())
            }
            PickerAction::Commit(item) => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.remember(item);
                }
                self.wl.commit(self.done, Some(item.text), None, None)?;
                self.close_picker()
            }
            PickerAction::Close => self.close_picker(),
        }
    }

    /// Sends decided keys to the app, in order, and repeats kept ones.
    fn flush_keys(&mut self) -> io::Result<()> {
        for decided in self.keys.take_decided() {
            match decided {
                Decided::Forward { key, pressed } => self.wl.forward(key, pressed)?,
                Decided::Kept { key } => {
                    if self.held.contains(&key) && !keys::is_modifier(self.keyboard.keysym(key)) {
                        self.repeat.start(key, &self.keyboard, Instant::now());
                    }
                }
            }
        }
        Ok(())
    }

    /// Opens the picker: into the active field, or with none active, in
    /// the middle of the screen with the pick copied to the clipboard
    /// (the compositor places it and copies the commit).
    fn open_picker(&mut self) -> io::Result<()> {
        if let Some(engine) = self.engine.as_mut() {
            engine.reset()?;
        }
        if !self.preedit.text.is_empty() {
            self.preedit = Preedit::default();
            self.wl.commit(self.done, None, None, None)?;
        }
        self.candidates = None;
        let mut picker = Picker::new();
        picker.copies = !self.active;
        self.picker = Some(picker);
        self.wl.grab_keyboard()?;
        self.dirty = true;
        Ok(())
    }

    fn close_picker(&mut self) -> io::Result<()> {
        self.picker = None;
        self.repeat.stop(None);
        if !self.engine_ready() {
            self.release_keyboard()?;
        }
        self.update_popup()?;
        if self.picker_only {
            self.quit = true;
        }
        Ok(())
    }

    fn messages(&mut self, messages: Vec<Msg>) -> io::Result<()> {
        for message in messages {
            match message {
                Msg::Candidate(index) => {
                    if let Some(engine) = self.engine.as_mut() {
                        engine.select_candidate(index)?;
                    }
                }
                Msg::Page(next) => {
                    if let Some(engine) = self.engine.as_mut() {
                        engine.page(next)?;
                    }
                }
                Msg::Pick(_) | Msg::Tab(_) => {
                    let action = self
                        .picker
                        .as_mut()
                        .map_or(PickerAction::None, |picker| picker.click(&message));
                    self.picker_action(action)?;
                }
            }
        }
        Ok(())
    }

    fn handle_engine(&mut self, replies: Vec<Reply>) -> io::Result<()> {
        for reply in replies {
            match reply {
                Reply::Key { serial, handled } => {
                    self.keys.answer(serial, handled);
                    self.flush_keys()?;
                }
                Reply::Restarted => {
                    self.keys.forward_all();
                    self.flush_keys()?;
                    self.candidates = None;
                    self.dirty = true;
                    if self.active
                        && let Some(engine) = self.engine.as_mut()
                    {
                        engine.set_content_type(self.field.content)?;
                        engine.focus_in()?;
                        if let Some((text, cursor, anchor)) = self.field.surrounding.as_ref() {
                            engine.set_surrounding(text, *cursor, *anchor)?;
                        }
                    }
                }
                Reply::Event(_) if !self.active || self.picker.is_some() => {}
                Reply::Event(event) => self.engine_event(event)?,
            }
        }
        Ok(())
    }

    fn engine_event(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Commit(text) => {
                let preedit = self.preedit_args();
                self.wl.commit(
                    self.done,
                    Some(&text),
                    preedit.as_ref().map(|(t, b, e)| (t.as_str(), *b, *e)),
                    None,
                )?;
            }
            Event::Preedit(preedit) => {
                if preedit == self.preedit {
                    return Ok(());
                }
                self.preedit = preedit;
                if self.field.content.purpose == engine::PURPOSE_TERMINAL {
                    // Terminals cannot draw it: the popup shows it.
                    self.update_popup()?;
                }
                let preedit = self.preedit_args();
                self.wl.commit(
                    self.done,
                    None,
                    preedit.as_ref().map(|(t, b, e)| (t.as_str(), *b, *e)),
                    None,
                )?;
            }
            Event::Candidates(candidates) => {
                if candidates != self.candidates {
                    self.candidates = candidates;
                    self.update_popup()?;
                }
            }
            Event::DeleteSurrounding { offset, length } => {
                let surrounding = self
                    .field
                    .surrounding
                    .as_ref()
                    .map(|(text, cursor, _)| (text.as_str(), *cursor));
                if let Some(delete) = engine::delete_bytes(surrounding, offset, length) {
                    let preedit = self.preedit_args();
                    self.wl.commit(
                        self.done,
                        None,
                        preedit.as_ref().map(|(t, b, e)| (t.as_str(), *b, *e)),
                        Some(delete),
                    )?;
                }
            }
            Event::Forward {
                keysym, release, ..
            } => {
                if let Some(key) = self.keyboard.key_for(keysym) {
                    self.wl.forward(key, !release)?;
                }
            }
        }
        Ok(())
    }

    /// The preedit as `set_preedit_string` takes it (none when empty).
    fn preedit_args(&self) -> Option<(String, i32, i32)> {
        if self.preedit.text.is_empty() {
            return None;
        }
        let (begin, end) = self
            .preedit
            .cursor
            .map_or((-1, -1), |(b, e)| (b as i32, e as i32));
        Some((self.preedit.text.clone(), begin, end))
    }

    /// The candidates to show; in a terminal, which cannot draw composed
    /// text, the composition leads the popup's text line.
    fn shown_candidates(&self) -> Option<Candidates> {
        let terminal = self.field.content.purpose == engine::PURPOSE_TERMINAL;
        if !terminal || self.preedit.text.is_empty() {
            return self.candidates.clone();
        }
        let mut list = self.candidates.clone().unwrap_or_default();
        list.aux = if list.aux.is_empty() {
            self.preedit.text.clone()
        } else {
            format!("{} · {}", self.preedit.text, list.aux)
        };
        Some(list)
    }

    /// Shows, redraws, or removes the popup for what is open.
    fn update_popup(&mut self) -> io::Result<()> {
        let shown = self.shown_candidates();
        let wanted = self.picker.is_some() || (self.active && shown.is_some());
        if !wanted {
            self.dirty = false;
            self.wl.close_popup()?;
            self.renderer.clear();
            return Ok(());
        }
        self.wl.open_popup()?;
        if !self.wl.popup_ready() {
            self.dirty = true;
            return Ok(());
        }
        self.dirty = false;
        let (node, size) = if let Some(picker) = self.picker.as_ref() {
            (picker.view(), ui::PICKER_SIZE)
        } else if let Some(list) = shown.as_ref() {
            let renderer = &mut self.renderer;
            let size = ui::candidates_size(list, |text, style| renderer.measure(text, style));
            (ui::candidates(list), size)
        } else {
            return Ok(());
        };
        let frame = self.renderer.render(node, size)?;
        self.wl
            .show_popup(frame.width, frame.height, size, frame.pixels, frame.glass)
    }

    /// `p` lines from the compositor ask for the picker.
    fn read_commands(&mut self) -> io::Result<()> {
        let mut buffer = [0u8; 64];
        let count = io::stdin().lock().read(&mut buffer)?;
        if count == 0 {
            // The compositor is gone.
            self.stdin_open = false;
            self.quit = true;
            return Ok(());
        }
        self.command.extend_from_slice(&buffer[..count]);
        while let Some(end) = self.command.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.command.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line[..end]).into_owned();
            match parse_command(&line) {
                Some(Command::Picker) => {
                    if self.picker.is_some() {
                        self.close_picker()?;
                    } else {
                        self.open_picker()?;
                    }
                }
                Some(Command::X11(display)) => {
                    if let Some(engine) = self.engine.as_mut()
                        && let Err(error) = engine.serve_x11(&display)
                    {
                        eprintln!(
                            "crystal-ime: X11 apps on {display} get no input method: {error}"
                        );
                    }
                }
                None => {}
            }
        }
        // A command is a short line; anything longer is not one.
        if self.command.len() > 256 {
            self.command.clear();
        }
        Ok(())
    }

    fn run(&mut self) -> io::Result<()> {
        // The state sent when the input method was made (a field may be
        // active already).
        for event in self.wl.read()? {
            self.handle_wayland(event, Instant::now())?;
        }
        // Asked for at start and no field became active: a free picker.
        if std::mem::take(&mut self.picker_wanted) {
            self.open_picker()?;
        }
        while !self.quit {
            let now = Instant::now();
            self.keys.expire(now);
            self.flush_keys()?;
            if let Some(key) = self.repeat.due(&self.keyboard, now) {
                self.key(key, true, now, true)?;
            }
            if self.dirty && (!self.wl.has_popup() || self.wl.popup_ready()) {
                self.update_popup()?;
            }
            if self.quit {
                break;
            }
            let deadline = [self.keys.deadline(), self.repeat.deadline()]
                .into_iter()
                .flatten()
                .min()
                .map(|at| at.saturating_duration_since(Instant::now()));
            let (wayland, commands, bus, child) = {
                let mut fds = vec![PollFd::readable(self.wl.fd())];
                let stdin = io::stdin();
                let stdin_at = self.stdin_open.then(|| {
                    fds.push(PollFd::readable(stdin.as_fd()));
                    fds.len() - 1
                });
                let engine_at = self.engine.as_ref().map(|engine| {
                    fds.push(PollFd::readable(engine.bus().as_fd()));
                    fds.len() - 1
                });
                let child_at = self
                    .engine
                    .as_ref()
                    .and_then(|engine| engine.child_fd())
                    .map(|fd| {
                        fds.push(PollFd::readable(fd));
                        fds.len() - 1
                    });
                crystal_sys::poll::wait(&mut fds, deadline)?;
                let ready = |at: Option<usize>| at.is_some_and(|at| fds[at].is_ready());
                (
                    fds[0].is_ready(),
                    ready(stdin_at),
                    ready(engine_at),
                    ready(child_at),
                )
            };
            if child && let Some(engine) = self.engine.as_mut() {
                engine.reap();
            }
            if wayland {
                for event in self.wl.read()? {
                    self.handle_wayland(event, Instant::now())?;
                }
            }
            if commands {
                self.read_commands()?;
            }
            if bus {
                match self.engine.as_mut().map(|engine| engine.read()) {
                    Some(Ok(replies)) => self.handle_engine(replies)?,
                    Some(Err(error)) => {
                        // The session bus went away: keys go straight to
                        // apps from now on.
                        eprintln!("crystal-ime: engine lost: {error}");
                        self.engine = None;
                        self.keys.forward_all();
                        self.flush_keys()?;
                        self.candidates = None;
                        if self.picker.is_none() {
                            self.release_keyboard()?;
                        }
                        self.update_popup()?;
                    }
                    None => {}
                }
            }
        }
        // Keys the app holds are released before the grab goes.
        self.release_keyboard()?;
        self.wl.close_popup()
    }
}

/// A line on the command pipe from the compositor.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    /// `p`: open or close the picker.
    Picker,
    /// `x :1`: X11 apps run on this display.
    X11(String),
}

fn parse_command(line: &str) -> Option<Command> {
    let line = line.trim();
    if line == "p" {
        return Some(Command::Picker);
    }
    let display = line.strip_prefix("x ")?.trim();
    // `:N` only: the display is passed on to the engine and `ibus-x11`.
    let number = display.strip_prefix(':')?;
    (!number.is_empty() && number.len() <= 4 && number.bytes().all(|b| b.is_ascii_digit()))
        .then(|| Command::X11(display.to_owned()))
}

struct Options {
    engine: String,
    picker: bool,
}

fn options() -> Result<Options, String> {
    let mut options = Options {
        engine: "none".into(),
        picker: false,
    };
    for arg in std::env::args().skip(1) {
        if let Some(engine) = arg.strip_prefix("--engine=") {
            options.engine = engine.to_owned();
        } else if arg == "--picker" {
            options.picker = true;
        } else {
            return Err(format!("unknown argument {arg}"));
        }
    }
    Ok(options)
}

/// The connection the compositor made for this process (descriptor 3).
fn compositor_connection() -> io::Result<crystal_sys::net::UnixStream> {
    if std::env::var("CRYSTAL_IME_FD").as_deref() != Ok("3") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "crystal-ime runs only from the compositor (CRYSTAL_IME_FD is not 3)",
        ));
    }
    crystal_sys::net::take_inherited_stream(3)
}

fn run() -> io::Result<()> {
    let options = options().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let wl = Wl::connect(compositor_connection()?)?;
    let engine = match options.engine.as_str() {
        "none" => None,
        name => match engine::open(name) {
            Ok(engine) => Some(engine),
            Err(error) => {
                eprintln!("crystal-ime: {name} is not available ({error}); keys go to apps");
                None
            }
        },
    };
    if engine.is_none() && !options.picker {
        // Nothing to do until the picker is asked for: stay small.
        eprintln!("crystal-ime: no engine; waiting for the picker");
    }
    let mut ime = Ime {
        wl,
        engine,
        picker_only: options.picker && options.engine == "none",
        keyboard: Keyboard::default(),
        keymap: None,
        keys: KeyQueue::default(),
        repeat: Repeat::default(),
        held: std::collections::HashSet::new(),
        active: false,
        pending_active: None,
        field: Field::default(),
        pending_field: Field::default(),
        done: 0,
        preedit: Preedit::default(),
        candidates: None,
        picker: None,
        picker_wanted: options.picker,
        renderer: Renderer::new(),
        dirty: false,
        stdin_open: true,
        command: Vec::new(),
        quit: false,
    };
    ime.run()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("crystal-ime: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_parsed_strictly() {
        assert_eq!(parse_command("p"), Some(Command::Picker));
        assert_eq!(parse_command("x :1"), Some(Command::X11(":1".into())));
        assert_eq!(parse_command("x :1; rm -rf /"), None);
        assert_eq!(parse_command("x host:0"), None);
        assert_eq!(parse_command("x :"), None);
        assert_eq!(parse_command("q"), None);
    }
}
