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
//! It runs on `crystal-ui`'s single-poll-set runner with no initial surface,
//! opening a `SurfaceRoleSpec::InputPopup` surface only while candidates or
//! the picker are visible; the only timers are a key's answer deadline and
//! key repeat while a key is held.

mod emoji;
mod engine;
mod fcitx;
mod ibus;
mod keys;
mod osk;
mod ui;

use crystal_sys::fd::AsFd;
use crystal_ui::tree::Node;
use crystal_ui::{
    App, InputMethodEvent, Redraw, RunOptions, Source, SourceSet, SurfaceId, SurfaceRoleSpec,
    SurfaceSpec, UpdateCx, ViewCx, run_without_surface,
};
use engine::{Candidates, ContentType, Engine, Event, Preedit, Reply};
use keys::{Decided, KeyQueue, Keyboard, Repeat};
use osk::{OnScreenKeyboard, OskAction};
use std::collections::HashSet;
use std::io::{self, Read};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use ui::{Msg, Picker, PickerAction};

const POPUP: SurfaceId = SurfaceId(1);
const OSK: SurfaceId = SurfaceId(2);
const SRC_ENGINE_CHILD: u32 = 1;
const SRC_STDIN: u32 = 2;
const SRC_ENGINE_BUS: u32 = 3;
/// Minimal keymap placeholder uploaded to `zwp_virtual_keyboard_v1` when
/// the on-screen keyboard sends control keys without an active keyboard
/// grab (`crystal-comp` interprets virtual keys with its own keymap).
const FALLBACK_KEYMAP: &str = "xkb_keymap {}\n";

/// The text input's state, double-buffered until `done`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Field {
    surrounding: Option<(String, usize, usize)>,
    content: ContentType,
}

struct Ime {
    engine: Option<Box<dyn Engine>>,
    /// Started for one pick: exit when the picker closes.
    picker_only: bool,
    keyboard: Keyboard,
    keymap: Option<String>,
    keys: KeyQueue,
    repeat: Repeat,
    /// Keys physically down: an engine's late answer never starts repeat
    /// for a key already released.
    held: HashSet<u32>,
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
    /// The picker was asked for at startup.
    picker_wanted: bool,
    /// Logical size of the currently open `InputPopup` surface, if any.
    popup_size: Option<(u32, u32)>,
    /// On-screen keyboard state (touch, 2-in-1 tablet mode, phone).
    osk: OnScreenKeyboard,
    /// Auto-show the on-screen keyboard whenever a text field is active.
    osk_enabled: bool,
    /// Explicit `show_input_panel` override for the current active field.
    osk_forced: bool,
    /// User tapped Dismiss (`⌄`) for the current active field.
    osk_dismissed: bool,
    /// Logical width of the output hosting the on-screen keyboard.
    osk_output_width: u32,
    /// Logical size of the currently open OSK `InputPopup` surface, if any.
    osk_size: Option<(u32, u32)>,
    stdin: io::Stdin,
    stdin_open: bool,
    /// A command line read in part.
    command: Vec<u8>,
    failed: Arc<AtomicBool>,
}

impl Ime {
    fn engine_ready(&self) -> bool {
        self.engine.is_some()
    }

    fn shutdown(&mut self, cx: &mut UpdateCx) {
        self.release_keyboard(cx);
        if self.popup_size.take().is_some() {
            cx.close_surface(POPUP);
        }
        if self.osk_size.take().is_some() {
            cx.close_surface(OSK);
        }
        cx.quit();
    }

    fn ensure_virtual_keymap(&mut self, cx: &mut UpdateCx) {
        if self.keymap.is_none() {
            cx.virtual_keyboard_keymap(FALLBACK_KEYMAP.to_owned());
            self.keymap = Some(FALLBACK_KEYMAP.to_owned());
        }
    }

    fn should_exit_idle(&self) -> bool {
        self.picker_only && !self.osk_enabled && self.picker.is_none() && self.osk_size.is_none()
    }

    fn engine_lost(&mut self, error: io::Error, cx: &mut UpdateCx) -> Redraw {
        // The session bus went away: keys go straight to apps from now on.
        eprintln!("crystal-ime: engine lost: {error}");
        self.engine = None;
        self.keys.forward_all();
        self.flush_keys(cx);
        self.candidates = None;
        if self.picker.is_none() {
            self.release_keyboard(cx);
        }
        self.sync_popup(cx)
    }

    /// Applies the state the compositor sent since the last `done`.
    fn done(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.done = self.done.wrapping_add(1);
        let mut redraw = Redraw::None;
        match self.pending_active.take() {
            Some(true) => {
                self.active = true;
                self.field = Field::default();
                self.preedit = Preedit::default();
                self.candidates = None;
                self.osk_dismissed = false;
                self.osk_forced = false;
                self.osk.apply_content_type(ContentType::default());
                if let Some(engine) = self.engine.as_mut() {
                    if let Err(error) = engine.focus_in() {
                        return self.engine_lost(error, cx);
                    }
                    cx.input_method_grab_keyboard();
                }
                if std::mem::take(&mut self.picker_wanted) {
                    redraw = redraw.max(self.open_picker(cx));
                } else if let Some(picker) = self.picker.as_mut() {
                    // A free picker now types into the field.
                    picker.copies = false;
                    redraw = redraw.max(self.sync_popup(cx));
                }
                redraw = redraw.max(self.sync_osk(cx));
            }
            Some(false) => return self.deactivate(cx),
            None => {}
        }
        if !self.active {
            return redraw;
        }
        let field = std::mem::take(&mut self.pending_field);
        if field.content != self.field.content {
            self.osk.apply_content_type(field.content);
            redraw = redraw.max(self.sync_osk(cx));
        }
        if let Some(engine) = self.engine.as_mut() {
            if (field.content != self.field.content || self.field == Field::default())
                && let Err(error) = engine.set_content_type(field.content)
            {
                return self.engine_lost(error, cx);
            }
            if let Some((text, cursor, anchor)) = field.surrounding.as_ref()
                && field.surrounding != self.field.surrounding
                && let Err(error) = engine.set_surrounding(text, *cursor, *anchor)
            {
                return self.engine_lost(error, cx);
            }
        }
        // Surrounding text is resent with every change; keep the last.
        self.pending_field = Field {
            surrounding: None,
            content: field.content,
        };
        self.field = field;
        redraw
    }

    fn deactivate(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.active = false;
        self.preedit = Preedit::default();
        self.candidates = None;
        self.picker = None;
        self.osk_forced = false;
        self.osk_dismissed = false;
        self.repeat.stop(None);
        if let Some(engine) = self.engine.as_mut() {
            let err = engine.focus_out().and_then(|()| engine.reset());
            if let Err(error) = err {
                self.engine_lost(error, cx);
            }
        }
        self.keys.forward_all();
        self.flush_keys(cx);
        if !self.engine_ready() {
            self.release_keyboard(cx);
        }
        let redraw = self.sync_popup(cx).max(self.sync_osk(cx));
        if self.should_exit_idle() {
            self.shutdown(cx);
        }
        redraw
    }

    /// Ends the grab; the app gets releases for keys it holds.
    fn release_keyboard(&mut self, cx: &mut UpdateCx) {
        // Their releases go elsewhere now.
        self.held.clear();
        for key in self.keys.release_forwarded() {
            cx.virtual_keyboard_key(key, false);
        }
        cx.input_method_release_keyboard();
    }

    /// A key from the grab (or a repeat of a kept one).
    fn key(
        &mut self,
        key: u32,
        pressed: bool,
        now: Instant,
        repeated: bool,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if !pressed {
            self.held.remove(&key);
            self.repeat.stop(Some(key));
        } else if !repeated {
            self.held.insert(key);
            self.repeat.stop(None);
        }
        if self.picker.is_some() {
            if pressed {
                return self.picker_key(key, now, repeated, cx);
            }
            self.keys.release(key);
            self.flush_keys(cx);
            return Redraw::None;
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
            Some(Err(_)) | None if pressed => self.keys.press_forward(key),
            _ => self.keys.release(key),
        }
        self.flush_keys(cx);
        Redraw::None
    }

    fn picker_key(&mut self, key: u32, now: Instant, repeated: bool, cx: &mut UpdateCx) -> Redraw {
        let keysym = self.keyboard.keysym(key);
        // Shortcuts (Control, Alt) are not typed into the search.
        let text = (!self.keyboard.shortcut_held())
            .then(|| self.keyboard.text(key))
            .flatten();
        let shift = self.keyboard.x_state() & 1 != 0;
        let Some(picker) = self.picker.as_mut() else {
            return Redraw::None;
        };
        let action = picker.key(keysym, text.as_deref(), shift);
        if !repeated && !keys::is_modifier(keysym) {
            self.repeat.start(key, &self.keyboard, now);
        }
        self.picker_action(action, cx)
    }

    fn picker_action(&mut self, action: PickerAction, cx: &mut UpdateCx) -> Redraw {
        match action {
            PickerAction::None => Redraw::None,
            PickerAction::Redraw => self.sync_popup(cx),
            PickerAction::Commit(item) => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.remember(item);
                }
                cx.input_method_commit(self.done, Some(item.text.to_owned()), None, None);
                self.close_picker(cx)
            }
            PickerAction::Close => self.close_picker(cx),
        }
    }

    /// Sends decided keys to the app, in order, and repeats kept ones.
    fn flush_keys(&mut self, cx: &mut UpdateCx) {
        for decided in self.keys.take_decided() {
            match decided {
                Decided::Forward { key, pressed } => cx.virtual_keyboard_key(key, pressed),
                Decided::Kept { key } => {
                    if self.held.contains(&key) && !keys::is_modifier(self.keyboard.keysym(key)) {
                        self.repeat.start(key, &self.keyboard, Instant::now());
                    }
                }
            }
        }
    }

    /// Opens the picker: into the active field, or with none active, in
    /// the middle of the screen with the pick copied to the clipboard
    /// (the compositor places it and copies the commit).
    fn open_picker(&mut self, cx: &mut UpdateCx) -> Redraw {
        if let Some(engine) = self.engine.as_mut()
            && let Err(error) = engine.reset()
        {
            self.engine_lost(error, cx);
        }
        if !self.preedit.text.is_empty() {
            self.preedit = Preedit::default();
            cx.input_method_commit(self.done, None, None, None);
        }
        self.candidates = None;
        let mut picker = Picker::new();
        picker.copies = !self.active;
        self.picker = Some(picker);
        cx.input_method_grab_keyboard();
        self.sync_popup(cx).max(self.sync_osk(cx))
    }

    fn close_picker(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.picker = None;
        self.repeat.stop(None);
        if !self.engine_ready() {
            self.release_keyboard(cx);
        }
        let redraw = self.sync_popup(cx).max(self.sync_osk(cx));
        if self.should_exit_idle() {
            self.shutdown(cx);
        }
        redraw
    }

    fn sync_osk(&mut self, cx: &mut UpdateCx) -> Redraw {
        let show = self.active
            && self.picker.is_none()
            && !self.osk_dismissed
            && (self.osk_enabled || self.osk_forced);
        let wanted = show.then(|| osk::osk_size(self.osk_output_width));
        match (wanted, self.osk_size) {
            (None, Some(_)) => {
                self.osk_size = None;
                cx.close_surface(OSK);
                Redraw::None
            }
            (None, None) => Redraw::None,
            (Some(size), None) => {
                self.osk_size = Some(size);
                cx.open_surface(
                    OSK,
                    SurfaceSpec {
                        role: SurfaceRoleSpec::InputPopup,
                        initial_size: size,
                        min_size: None,
                        argb: true,
                    },
                );
                Redraw::View
            }
            (Some(size), Some(old)) => {
                if size != old {
                    self.osk_size = Some(size);
                    cx.resize_surface(OSK, size.0, size.1);
                }
                cx.invalidate_surface(OSK, Redraw::View);
                Redraw::View
            }
        }
    }

    fn handle_engine(&mut self, replies: Vec<Reply>, cx: &mut UpdateCx) -> Redraw {
        let mut redraw = Redraw::None;
        for reply in replies {
            match reply {
                Reply::Key { serial, handled } => {
                    self.keys.answer(serial, handled);
                    self.flush_keys(cx);
                }
                Reply::Restarted => {
                    self.keys.forward_all();
                    self.flush_keys(cx);
                    self.candidates = None;
                    redraw = redraw.max(self.sync_popup(cx));
                    if self.active
                        && let Some(engine) = self.engine.as_mut()
                    {
                        let res = engine
                            .set_content_type(self.field.content)
                            .and_then(|()| engine.focus_in())
                            .and_then(|()| {
                                if let Some((text, cursor, anchor)) =
                                    self.field.surrounding.as_ref()
                                {
                                    engine.set_surrounding(text, *cursor, *anchor)
                                } else {
                                    Ok(())
                                }
                            });
                        if let Err(error) = res {
                            return self.engine_lost(error, cx);
                        }
                    }
                }
                Reply::Event(_) if !self.active || self.picker.is_some() => {}
                Reply::Event(event) => redraw = redraw.max(self.engine_event(event, cx)),
            }
        }
        redraw
    }

    fn engine_event(&mut self, event: Event, cx: &mut UpdateCx) -> Redraw {
        match event {
            Event::Commit(text) => {
                let preedit = preedit_args(&self.preedit);
                cx.input_method_commit(self.done, Some(text), preedit, None);
                Redraw::None
            }
            Event::Preedit(preedit) => {
                if preedit == self.preedit {
                    return Redraw::None;
                }
                self.preedit = preedit;
                let redraw = if self.field.content.purpose == engine::PURPOSE_TERMINAL {
                    // Terminals cannot draw it: the popup shows it.
                    self.sync_popup(cx)
                } else {
                    Redraw::None
                };
                let preedit = preedit_args(&self.preedit);
                cx.input_method_commit(self.done, None, preedit, None);
                redraw
            }
            Event::Candidates(candidates) => {
                if candidates != self.candidates {
                    self.candidates = candidates;
                    self.sync_popup(cx)
                } else {
                    Redraw::None
                }
            }
            Event::DeleteSurrounding { offset, length } => {
                let surrounding = self
                    .field
                    .surrounding
                    .as_ref()
                    .map(|(text, cursor, _)| (text.as_str(), *cursor));
                if let Some(delete) = engine::delete_bytes(surrounding, offset, length) {
                    let preedit = preedit_args(&self.preedit);
                    cx.input_method_commit(self.done, None, preedit, Some(delete));
                }
                Redraw::None
            }
            Event::Forward {
                keysym, release, ..
            } => {
                if let Some(key) = self.keyboard.key_for(keysym) {
                    cx.virtual_keyboard_key(key, !release);
                }
                Redraw::None
            }
        }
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

    /// Opens, resizes, invalidates, or closes the `InputPopup` surface for
    /// what is currently visible.
    fn sync_popup(&mut self, cx: &mut UpdateCx) -> Redraw {
        let wanted = if self.picker.is_some() {
            Some(ui::PICKER_SIZE)
        } else if self.active {
            self.shown_candidates().map(|list| {
                ui::candidates_size(&list, |text, style| {
                    crystal_ui::text::view_text_width(text, style.size)
                })
            })
        } else {
            None
        };
        match (wanted, self.popup_size) {
            (None, Some(_)) => {
                self.popup_size = None;
                cx.close_surface(POPUP);
                Redraw::None
            }
            (None, None) => Redraw::None,
            (Some(size), None) => {
                self.popup_size = Some(size);
                cx.open_surface(
                    POPUP,
                    SurfaceSpec {
                        role: SurfaceRoleSpec::InputPopup,
                        initial_size: size,
                        min_size: None,
                        argb: true,
                    },
                );
                Redraw::View
            }
            (Some(size), Some(old)) => {
                if size != old {
                    self.popup_size = Some(size);
                    cx.resize_surface(POPUP, size.0, size.1);
                }
                cx.invalidate_surface(POPUP, Redraw::View);
                Redraw::View
            }
        }
    }

    /// `p` lines from the compositor ask for the picker.
    fn read_commands(&mut self, cx: &mut UpdateCx) -> Redraw {
        let mut buffer = [0u8; 64];
        let count = match self.stdin.lock().read(&mut buffer) {
            Ok(0) | Err(_) => {
                // The compositor is gone.
                self.stdin_open = false;
                self.shutdown(cx);
                return Redraw::None;
            }
            Ok(count) => count,
        };
        let mut redraw = Redraw::None;
        self.command.extend_from_slice(&buffer[..count]);
        while let Some(end) = self.command.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.command.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line[..end]).into_owned();
            match parse_command(&line) {
                Some(Command::Picker) => {
                    if self.picker.is_some() {
                        redraw = redraw.max(self.close_picker(cx));
                    } else {
                        redraw = redraw.max(self.open_picker(cx));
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
                Some(Command::OskMode { enabled, width }) => {
                    self.osk_enabled = enabled;
                    if let Some(width) = width {
                        self.osk_output_width = width;
                    }
                    if !enabled {
                        self.osk_forced = false;
                    }
                    redraw = redraw.max(self.sync_osk(cx));
                    if !enabled && !self.engine_ready() && self.picker.is_none() {
                        self.shutdown(cx);
                        return Redraw::None;
                    }
                }
                Some(Command::OskVisible { visible, width }) => {
                    if let Some(width) = width {
                        self.osk_output_width = width;
                    }
                    if visible {
                        self.osk_dismissed = false;
                        self.osk_forced = true;
                    } else {
                        self.osk_dismissed = true;
                        self.osk_forced = false;
                    }
                    redraw = redraw.max(self.sync_osk(cx));
                }
                None => {}
            }
        }
        // A command is a short line; anything longer is not one.
        if self.command.len() > 256 {
            self.command.clear();
        }
        redraw
    }
}

impl App for Ime {
    type Msg = Msg;

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        if std::mem::take(&mut self.picker_wanted) {
            return self.open_picker(cx);
        }
        Redraw::None
    }

    fn view(&self, _cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        if let Some(picker) = self.picker.as_ref() {
            picker.view()
        } else if let Some(list) = self.shown_candidates() {
            ui::candidates(&list)
        } else {
            Node::column(Vec::new())
        }
    }

    fn view_surface(&self, surface: SurfaceId, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        if surface == OSK {
            self.osk.view()
        } else {
            self.view(cx)
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Candidate(index) => {
                if let Some(engine) = self.engine.as_mut()
                    && let Err(error) = engine.select_candidate(index)
                {
                    return self.engine_lost(error, cx);
                }
                Redraw::None
            }
            Msg::Page(direction) => {
                if let Some(engine) = self.engine.as_mut()
                    && let Err(error) = engine.page(direction)
                {
                    return self.engine_lost(error, cx);
                }
                Redraw::None
            }
            Msg::Pick(_) | Msg::Tab(_) => {
                let action = self
                    .picker
                    .as_mut()
                    .map_or(PickerAction::None, |picker| picker.click(&msg));
                self.picker_action(action, cx)
            }
            Msg::Scroll(rows) => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.scroll(rows);
                    return self.sync_popup(cx);
                }
                Redraw::None
            }
            Msg::Osk(key) => {
                let layer_before = self.osk.layer();
                match self.osk.press(&key) {
                    OskAction::Redraw => self.sync_osk(cx),
                    OskAction::Commit(text) => {
                        if self.active {
                            cx.input_method_commit(self.done, Some(text), None, None);
                        }
                        if self.osk.layer() != layer_before {
                            self.sync_osk(cx)
                        } else {
                            Redraw::None
                        }
                    }
                    OskAction::VirtualKey(evdev) => {
                        self.ensure_virtual_keymap(cx);
                        cx.virtual_keyboard_key(evdev, true);
                        cx.virtual_keyboard_key(evdev, false);
                        Redraw::None
                    }
                    OskAction::Dismiss => {
                        self.osk_dismissed = true;
                        self.osk_forced = false;
                        self.sync_osk(cx)
                    }
                }
            }
        }
    }

    fn on_input_method(&mut self, event: InputMethodEvent, cx: &mut UpdateCx) -> Redraw {
        match event {
            InputMethodEvent::Activate => {
                self.pending_active = Some(true);
                self.pending_field = Field::default();
                Redraw::None
            }
            InputMethodEvent::Deactivate => {
                self.pending_active = Some(false);
                Redraw::None
            }
            InputMethodEvent::Surrounding {
                text,
                cursor,
                anchor,
            } => {
                let (cursor, anchor) = (cursor as usize, anchor as usize);
                self.pending_field.surrounding = (text.is_char_boundary(cursor.min(text.len()))
                    && cursor <= text.len()
                    && anchor <= text.len())
                .then_some((text, cursor, anchor));
                Redraw::None
            }
            InputMethodEvent::ContentType { hint, purpose } => {
                self.pending_field.content = ContentType { hint, purpose };
                Redraw::None
            }
            InputMethodEvent::Done => self.done(cx),
            InputMethodEvent::Unavailable => {
                eprintln!("crystal-ime: another input method serves the seat");
                self.failed.store(true, Ordering::Relaxed);
                self.shutdown(cx);
                Redraw::None
            }
            InputMethodEvent::Keymap(text) => {
                self.keyboard.set_keymap(&text);
                if self.keymap.as_deref() != Some(text.as_str()) {
                    cx.virtual_keyboard_keymap(text.clone());
                    self.keymap = Some(text);
                }
                Redraw::None
            }
            InputMethodEvent::Modifiers(modifiers) => {
                self.keyboard.set_modifiers(modifiers);
                Redraw::None
            }
            InputMethodEvent::Repeat { rate, delay } => {
                self.keyboard.repeat = (rate, delay);
                Redraw::None
            }
            InputMethodEvent::Key { key, pressed } => {
                self.key(key, pressed, Instant::now(), false, cx)
            }
            InputMethodEvent::CursorRect { .. } => Redraw::None,
        }
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut set = SourceSet::new();
        if let Some(fd) = self.engine.as_ref().and_then(|engine| engine.child_fd()) {
            set.push(Source::new(SRC_ENGINE_CHILD, fd));
        }
        if self.stdin_open {
            set.push(Source::new(SRC_STDIN, self.stdin.as_fd()));
        }
        if let Some(engine) = self.engine.as_ref() {
            set.push(Source::new(SRC_ENGINE_BUS, engine.bus().as_fd()));
        }
        set
    }

    fn on_source(&mut self, source_id: u32, cx: &mut UpdateCx) -> Redraw {
        match source_id {
            SRC_ENGINE_CHILD => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.reap();
                }
                Redraw::None
            }
            SRC_STDIN => self.read_commands(cx),
            SRC_ENGINE_BUS => match self.engine.as_mut().map(|engine| engine.read()) {
                Some(Ok(replies)) => self.handle_engine(replies, cx),
                Some(Err(error)) => self.engine_lost(error, cx),
                None => Redraw::None,
            },
            _ => Redraw::None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        [self.keys.deadline(), self.repeat.deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    fn on_deadline(&mut self, now: Instant, cx: &mut UpdateCx) -> Redraw {
        self.keys.expire(now);
        self.flush_keys(cx);
        if let Some(key) = self.repeat.due(&self.keyboard, now) {
            return self.key(key, true, now, true, cx);
        }
        Redraw::None
    }
}

/// The preedit as `set_preedit_string` takes it (none when empty).
fn preedit_args(preedit: &Preedit) -> Option<(String, i32, i32)> {
    if preedit.text.is_empty() {
        return None;
    }
    let (begin, end) = preedit.cursor.map_or((-1, -1), |(b, e)| {
        (
            i32::try_from(b).unwrap_or(i32::MAX),
            i32::try_from(e).unwrap_or(i32::MAX),
        )
    });
    Some((preedit.text.clone(), begin, end))
}

/// A line on the command pipe from the compositor.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    /// `p`: open or close the picker.
    Picker,
    /// `x :1`: X11 apps run on this display.
    X11(String),
    /// `o 1 [width]` / `o 0`: enable or disable automatic on-screen keyboard.
    OskMode { enabled: bool, width: Option<u32> },
    /// `k 1 [width]` / `k 0`: explicitly show or hide the on-screen keyboard.
    OskVisible { visible: bool, width: Option<u32> },
}

fn parse_osk_args(rest: &str) -> Option<(bool, Option<u32>)> {
    let mut parts = rest.split_whitespace();
    let flag = match parts.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let width = match parts.next() {
        Some(raw) => {
            let value = raw.parse::<u32>().ok()?;
            Some(value.clamp(320, 4096))
        }
        None => None,
    };
    parts.next().is_none().then_some((flag, width))
}

fn parse_command(line: &str) -> Option<Command> {
    let line = line.trim();
    if line == "p" {
        return Some(Command::Picker);
    }
    if let Some(rest) = line.strip_prefix("o ") {
        let (enabled, width) = parse_osk_args(rest)?;
        return Some(Command::OskMode { enabled, width });
    }
    if let Some(rest) = line.strip_prefix("k ") {
        let (visible, width) = parse_osk_args(rest)?;
        return Some(Command::OskVisible { visible, width });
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
    osk: bool,
    width: u32,
}

fn options() -> Result<Options, String> {
    let mut options = Options {
        engine: "none".into(),
        picker: false,
        osk: false,
        width: 0,
    };
    for arg in std::env::args().skip(1) {
        if let Some(engine) = arg.strip_prefix("--engine=") {
            options.engine = engine.to_owned();
        } else if arg == "--picker" {
            options.picker = true;
        } else if arg == "--osk" {
            options.osk = true;
        } else if let Some(raw) = arg.strip_prefix("--width=") {
            options.width = raw
                .parse::<u32>()
                .map_err(|_| format!("invalid width {raw}"))?
                .clamp(320, 4096);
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

fn run() -> io::Result<bool> {
    let options = options().map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let stream = Arc::new(compositor_connection()?);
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
    if engine.is_none() && !options.picker && !options.osk {
        // Nothing to do until the picker or OSK is asked for: stay small.
        eprintln!("crystal-ime: no engine; waiting for the picker");
    }
    let failed = Arc::new(AtomicBool::new(false));
    let ime = Ime {
        engine,
        picker_only: options.picker && options.engine == "none" && !options.osk,
        keyboard: Keyboard::default(),
        keymap: None,
        keys: KeyQueue::default(),
        repeat: Repeat::default(),
        held: HashSet::new(),
        active: false,
        pending_active: None,
        field: Field::default(),
        pending_field: Field::default(),
        done: 0,
        preedit: Preedit::default(),
        candidates: None,
        picker: None,
        picker_wanted: options.picker,
        popup_size: None,
        osk: OnScreenKeyboard::default(),
        osk_enabled: options.osk,
        osk_forced: false,
        osk_dismissed: false,
        osk_output_width: options.width,
        osk_size: None,
        stdin: io::stdin(),
        stdin_open: true,
        command: Vec::new(),
        failed: Arc::clone(&failed),
    };
    run_without_surface(
        RunOptions {
            stream: Some(stream),
            ui_font_only: true,
            ..RunOptions::default()
        },
        ime,
    )?;
    Ok(!failed.load(Ordering::Relaxed))
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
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
        assert_eq!(
            parse_command("o 1 390"),
            Some(Command::OskMode {
                enabled: true,
                width: Some(390)
            })
        );
        assert_eq!(
            parse_command("o 0"),
            Some(Command::OskMode {
                enabled: false,
                width: None
            })
        );
        assert_eq!(
            parse_command("k 1 800"),
            Some(Command::OskVisible {
                visible: true,
                width: Some(800)
            })
        );
        assert_eq!(
            parse_command("k 0"),
            Some(Command::OskVisible {
                visible: false,
                width: None
            })
        );
        assert_eq!(parse_command("o 2"), None);
        assert_eq!(parse_command("o 1 extra args"), None);
        assert_eq!(parse_command("x :1; rm -rf /"), None);
        assert_eq!(parse_command("x host:0"), None);
        assert_eq!(parse_command("x :"), None);
        assert_eq!(parse_command("q"), None);
    }
}
