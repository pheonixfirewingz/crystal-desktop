//! Composed text input. Apps speak `zwp_text_input_v3`; Crystal's input
//! method, `crystal-ime`, speaks `zwp_input_method_v2` (with its keyboard
//! grab and popup surface) and forwards the keys it does not use through
//! `zwp_virtual_keyboard_v1`. The two input method globals are offered
//! only on the connection the compositor made for `crystal-ime` (see
//! [`is_ime_client`]): an input method sees every key typed into a text
//! field, so no other process may become one.
//!
//! The text input that has the keyboard and is enabled is the active one;
//! the input method serves only it. Its double-buffered state reaches the
//! input method on each text input commit; the input method's pending
//! preedit, commit, and deletion reach the app on each input method commit.
//! Password and PIN fields never reach the input method's keyboard grab or
//! show it their surrounding text.
//!
//! Popups are drawn below the text cursor (above it near the bottom of the
//! output) and hidden while nothing is active.

use super::{
    Arguments, ClientContext, Connection, InputHub, Keymap, Message, Object, Reader, RoutedInput,
    SurfaceRole, SurfaceSnapshot, ensure_new_id, error, keyboard_target, next_serial,
    protocol_error, protocol_error_code, queue_input,
};
use crate::sync::Locked;
use crystal_renderer::Rect;
use crystal_sys::fd::AsFd;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub(super) const TEXT_INPUT_VERSION: u32 = 2;
pub(super) const INPUT_METHOD_VERSION: u32 = 1;
pub(super) const VIRTUAL_KEYBOARD_VERSION: u32 = 1;

/// Client ids of `crystal-ime` connections, far from every other range
/// (public clients count up from 1, sandboxed ones from 1 << 48, a11y
/// consumers from 1 << 62).
const IME_ID_BASE: u64 = 1 << 60;
static NEXT_IME_ID: AtomicU64 = AtomicU64::new(IME_ID_BASE);

/// A client id for a new `crystal-ime` connection.
pub(super) fn next_ime_client_id() -> u64 {
    NEXT_IME_ID.fetch_add(1, Ordering::Relaxed)
}

/// Whether `client` is a connection the compositor made for `crystal-ime`.
pub(super) fn is_ime_client(client: u64) -> bool {
    (IME_ID_BASE..IME_ID_BASE << 1).contains(&client)
}

/// The protocols' limit on surrounding text, and Crystal's on committed
/// and preedit text.
const MAX_TEXT_BYTES: usize = 4000;
/// Events held for one connection before the oldest are dropped.
const MAX_QUEUED: usize = 512;
/// Popup surfaces one input method may have.
const MAX_POPUPS: usize = 4;
/// Space between the text cursor and a popup, in logical pixels.
const POPUP_GAP: i32 = 4;

// zwp_text_input_v3 content purposes and hints that mark secrets.
const PURPOSE_PASSWORD: u32 = 8;
const PURPOSE_PIN: u32 = 9;
const HINT_SENSITIVE_DATA: u32 = 0x80;

// zwp_input_method_v2 events.
const IM_ACTIVATE: u16 = 0;
const IM_DEACTIVATE: u16 = 1;
const IM_SURROUNDING_TEXT: u16 = 2;
const IM_TEXT_CHANGE_CAUSE: u16 = 3;
const IM_CONTENT_TYPE: u16 = 4;
const IM_DONE: u16 = 5;
const IM_UNAVAILABLE: u16 = 6;
// zwp_text_input_v3 events.
const TI_ENTER: u16 = 0;
const TI_LEAVE: u16 = 1;
const TI_PREEDIT_STRING: u16 = 2;
const TI_COMMIT_STRING: u16 = 3;
const TI_DELETE_SURROUNDING_TEXT: u16 = 4;
const TI_DONE: u16 = 5;

/// `zwp_text_input_v3` state, double-buffered until `commit`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TextState {
    /// Text around the cursor, with the cursor and anchor as byte offsets.
    surrounding: Option<(String, u32, u32)>,
    cause: u32,
    hint: u32,
    purpose: u32,
    /// The text cursor in surface coordinates.
    cursor: Option<Rect>,
}

impl TextState {
    /// A field whose content the input method must not see or shape.
    fn secret(&self) -> bool {
        matches!(self.purpose, PURPOSE_PASSWORD | PURPOSE_PIN)
            || self.hint & HINT_SENSITIVE_DATA != 0
    }
}

/// One `zwp_text_input_v3`.
#[derive(Debug, Default)]
pub(super) struct TextInput {
    enabled: bool,
    /// `enable` (true) or `disable` (false) since the last commit.
    pending_enable: Option<bool>,
    pending: PendingText,
    state: TextState,
    /// Commits received: the serial of `done`.
    serial: u32,
    /// The surface this text input was last told it entered.
    focus: Option<u32>,
    /// The version of the manager that made it.
    version: u32,
}

#[derive(Debug, Default)]
struct PendingText {
    surrounding: Option<(String, u32, u32)>,
    cause: Option<u32>,
    content_type: Option<(u32, u32)>,
    cursor: Option<Rect>,
}

/// One `zwp_input_method_v2`.
#[derive(Debug, Default)]
pub(super) struct InputMethod {
    /// False when another input method already serves the seat: the object
    /// got `unavailable` and its requests do nothing.
    live: bool,
    commit: Option<String>,
    preedit: Option<(String, i32, i32)>,
    delete: (u32, u32),
}

/// The active text input.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Active {
    client: u64,
    text_input: u32,
    surface: u32,
    state: TextState,
    serial: u32,
    /// The cursor relative to the surface's shown origin (its window
    /// geometry is cropped), in logical pixels.
    cursor: Option<Rect>,
}

/// Events for `crystal-ime`'s connection.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MethodEvent {
    Activate,
    Deactivate,
    State(TextState),
    Done,
    Key {
        key: u32,
        pressed: bool,
    },
    Modifiers([u32; 4]),
    /// `zwp_input_popup_surface_v2.text_input_rectangle`.
    PopupRect {
        popup: u32,
        rect: Rect,
    },
}

/// Events for an app's text input.
#[derive(Clone, Debug, PartialEq, Eq)]
enum InputEvent {
    Preedit {
        text_input: u32,
        text: String,
        begin: i32,
        end: i32,
    },
    Commit {
        text_input: u32,
        text: String,
    },
    Delete {
        text_input: u32,
        before: u32,
        after: u32,
    },
    Done {
        text_input: u32,
        serial: u32,
    },
}

/// What the text inputs and the input method share, kept in the input hub.
#[derive(Debug, Default)]
pub(super) struct ImeHub {
    /// `crystal-ime`'s client and `zwp_input_method_v2`.
    method: Option<(u64, u32)>,
    /// Its `zwp_input_method_keyboard_grab_v2`.
    grab: Option<u32>,
    /// Its popups: (wl_surface, zwp_input_popup_surface_v2).
    popups: Vec<(u32, u32)>,
    /// The rectangle last sent to each popup.
    popup_rects: HashMap<u32, Rect>,
    active: Option<Active>,
    to_method: VecDeque<MethodEvent>,
    to_inputs: HashMap<u64, VecDeque<InputEvent>>,
    /// Keys whose press went to the grab: their release goes there too.
    grabbed_keys: HashSet<u32>,
    /// `Super+.` was pressed: the main loop asks `crystal-ime` for the
    /// emoji picker.
    pub(super) picker_requested: bool,
    /// `zwp_text_input_v3` `show_input_panel` (`Some(true)`) or
    /// `hide_input_panel` (`Some(false)`), consumed by the main loop.
    pub(super) osk_requested: Option<bool>,
    /// The picker was asked for with no text field active: it shows in
    /// the middle of the output, takes the keyboard, and its pick goes to
    /// the clipboard. Ends with the input method's popups.
    free_picker: bool,
}

impl ImeHub {
    /// Forgets input popup `popup` (its object or its surface went).
    pub(super) fn popup_gone(&mut self, popup: u32) {
        self.popups.retain(|&(_, other)| other != popup);
        if self.popups.is_empty() {
            self.free_picker = false;
        }
        self.popup_rects.remove(&popup);
    }

    fn queue_method(&mut self, event: MethodEvent) {
        if self.method.is_none() {
            return;
        }
        if self.to_method.len() >= MAX_QUEUED {
            self.to_method.pop_front();
        }
        self.to_method.push_back(event);
    }

    fn queue_input_event(&mut self, client: u64, event: InputEvent) {
        let queue = self.to_inputs.entry(client).or_default();
        if queue.len() >= MAX_QUEUED {
            queue.pop_front();
        }
        queue.push_back(event);
    }

    /// Whether `client` has the active text field.
    pub(super) fn has_active(&self, client: u64) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.client == client)
    }

    /// Gives `client` an active text field.
    #[cfg(test)]
    pub(super) fn activate_for_test(&mut self, client: u64) {
        self.active = Some(Active {
            client,
            text_input: 1,
            surface: 1,
            state: TextState::default(),
            serial: 1,
            cursor: None,
        });
    }

    /// Commits `text` to `client`'s active text field as the input method
    /// would (the AI connection's `type_text`). False when it has none.
    pub(super) fn commit_for(&mut self, client: u64, text: &str) -> bool {
        let Some(active) = self
            .active
            .as_ref()
            .filter(|active| active.client == client)
        else {
            return false;
        };
        let (text_input, serial) = (active.text_input, active.serial);
        self.queue_input_event(
            client,
            InputEvent::Commit {
                text_input,
                text: text.to_owned(),
            },
        );
        self.queue_input_event(client, InputEvent::Done { text_input, serial });
        true
    }

    /// The input method's client, to wake after queueing for it.
    pub(super) fn method_client(&self) -> Option<u64> {
        self.method.map(|(client, _)| client)
    }

    fn deactivate(&mut self) {
        if self.active.take().is_some() {
            self.queue_method(MethodEvent::Deactivate);
            self.queue_method(MethodEvent::Done);
        }
    }

    /// Whether keys go through the input method's grab now.
    fn grabbing(&self) -> bool {
        self.grab.is_some()
            && match &self.active {
                Some(active) => !active.state.secret(),
                None => self.free_picker && !self.popups.is_empty(),
            }
    }

    /// `Super+.`: the picker opens into the active field, or free.
    pub(super) fn request_picker(&mut self) {
        self.picker_requested = true;
        self.free_picker = self.active.is_none();
    }
}

/// Deactivates the text input that lost the keyboard. Call after every
/// keyboard focus or grab change.
pub(super) fn sync_focus(hub: &mut InputHub) {
    let focus = keyboard_target(hub);
    if hub
        .ime
        .active
        .as_ref()
        .is_some_and(|active| Some((active.client, active.surface)) != focus)
    {
        hub.ime.deactivate();
    }
}

/// Routes a key to the input method's grab while it holds the keyboard
/// for the active text input. Returns whether the key was taken.
pub(super) fn grab_key(hub: &mut InputHub, key: u32, pressed: bool) -> bool {
    let ime = &mut hub.ime;
    let take = if pressed {
        ime.grabbing()
    } else {
        ime.grabbed_keys.contains(&key)
    };
    if !take {
        return false;
    }
    if pressed {
        ime.grabbed_keys.insert(key);
    } else {
        ime.grabbed_keys.remove(&key);
    }
    ime.queue_method(MethodEvent::Key { key, pressed });
    true
}

/// Releases the keys the grab holds: their releases go to the lock screen.
pub(super) fn release_grabbed_keys(hub: &mut InputHub) {
    for key in std::mem::take(&mut hub.ime.grabbed_keys) {
        let release = MethodEvent::Key {
            key,
            pressed: false,
        };
        hub.ime.queue_method(release);
    }
}

/// Mirrors modifier changes to the grab (the app gets them as well).
pub(super) fn grab_modifiers(hub: &mut InputHub, modifiers: [u32; 4]) {
    if hub.ime.grab.is_some() {
        hub.ime.queue_method(MethodEvent::Modifiers(modifiers));
    }
}

/// Height of `crystal-ime`'s bottom-docked on-screen keyboard (`crystal-ime/src/osk.rs`).
const OSK_HEIGHT: u32 = 236;

/// Whether `surface` is `crystal-ime`'s bottom-docked on-screen keyboard
/// rather than a caret-anchored candidate strip or the emoji picker.
fn is_osk_popup(surface: &SurfaceSnapshot, free_picker: bool) -> bool {
    !free_picker && surface.height == OSK_HEIGHT && surface.width >= 320
}

/// Bottom inset below the docked on-screen keyboard: clears the phone home
/// bar in phone layout and leaves a small glass margin on tablet/desktop.
fn osk_bottom_inset(phone: bool) -> i32 {
    if phone {
        crystal_renderer::Theme::PHONE_HOME_BAR_HEIGHT as i32
    } else {
        8
    }
}

/// Places `crystal-ime`'s popups: the on-screen keyboard docks centred at
/// the bottom of the output, while candidate/picker popups anchor to the
/// active text cursor (clamped above any open on-screen keyboard) and hide
/// while nothing is active. With `notify`, a changed cursor rectangle is
/// queued for the popup (the caller wakes the input method).
pub(super) fn place_popups(
    ime: &mut ImeHub,
    surfaces: &mut [SurfaceSnapshot],
    output: (u32, u32),
    phone: bool,
    notify: bool,
) {
    let Some((method_client, _)) = ime.method else {
        return;
    };
    if ime.popups.is_empty() {
        return;
    }
    let anchor = ime.active.as_ref().and_then(|active| {
        let surface = surfaces
            .iter()
            .find(|s| (s.client_id, s.surface_id) == (active.client, active.surface))?;
        let cursor = active.cursor.unwrap_or(Rect {
            x: 0,
            y: 0,
            width: 1,
            height: surface.height.min(32),
        });
        Some(Rect {
            x: surface.x + cursor.x,
            y: surface.y + cursor.y,
            width: cursor.width,
            height: cursor.height,
        })
    });
    // Place any on-screen keyboard popup first so caret-anchored candidate
    // popups stay above it rather than overlapping the keys.
    let mut caret_output = output;
    if anchor.is_some() {
        let inset = osk_bottom_inset(phone);
        for surface in surfaces.iter_mut() {
            if surface.client_id != method_client
                || !ime
                    .popups
                    .iter()
                    .any(|&(wl_surface, _)| wl_surface == surface.surface_id)
                || !is_osk_popup(surface, ime.free_picker)
            {
                continue;
            }
            surface.minimized = false;
            surface.x = (output.0 as i32 - surface.width as i32).max(0) / 2;
            surface.y = (output.1 as i32 - surface.height as i32 - inset).max(0);
            caret_output.1 = caret_output.1.min(surface.y.max(0) as u32);
        }
    }
    let mut changed = Vec::new();
    for surface in surfaces.iter_mut() {
        if surface.client_id != method_client {
            continue;
        }
        let Some(&(_, popup)) = ime
            .popups
            .iter()
            .find(|&&(wl_surface, _)| wl_surface == surface.surface_id)
        else {
            continue;
        };
        if is_osk_popup(surface, ime.free_picker) {
            if anchor.is_none() {
                surface.minimized = true;
            }
            continue;
        }
        let Some(cursor) = anchor else {
            // A free picker sits in the upper middle of the output.
            surface.minimized = !ime.free_picker;
            if ime.free_picker {
                surface.x = (output.0 as i32 - surface.width as i32).max(0) / 2;
                surface.y = (output.1 as i32 - surface.height as i32).max(0) / 3;
            }
            continue;
        };
        surface.minimized = false;
        let (x, y) = popup_position(cursor, (surface.width, surface.height), caret_output);
        surface.x = x;
        surface.y = y;
        let rect = Rect {
            x: cursor.x - x,
            y: cursor.y - y,
            width: cursor.width,
            height: cursor.height,
        };
        if notify && ime.popup_rects.get(&popup) != Some(&rect) {
            ime.popup_rects.insert(popup, rect);
            changed.push((popup, rect));
        }
    }
    for (popup, rect) in changed {
        ime.queue_method(MethodEvent::PopupRect { popup, rect });
    }
}

/// Where a `size` popup goes for the text `cursor`: below it, or above
/// when it would leave the output, and kept on the output sideways.
fn popup_position(cursor: Rect, size: (u32, u32), output: (u32, u32)) -> (i32, i32) {
    let (width, height) = (size.0 as i32, size.1 as i32);
    let (out_w, out_h) = (output.0 as i32, output.1 as i32);
    let below = cursor.y + cursor.height as i32 + POPUP_GAP;
    let y = if below + height > out_h && cursor.y - POPUP_GAP - height >= 0 {
        cursor.y - POPUP_GAP - height
    } else {
        below.min((out_h - height).max(0))
    };
    let x = cursor.x.min(out_w - width).max(0);
    (x, y)
}

/// Cleans up after a connection closed. Returns the input method's client
/// when it has events to read.
pub(super) fn client_gone(hub: &mut InputHub, client: u64) -> Option<u64> {
    let ime = &mut hub.ime;
    ime.to_inputs.remove(&client);
    if ime.method_client() == Some(client) {
        ime.method = None;
        ime.grab = None;
        ime.popups.clear();
        ime.free_picker = false;
        ime.popup_rects.clear();
        ime.to_method.clear();
        ime.grabbed_keys.clear();
        return None;
    }
    if ime.active.as_ref().is_some_and(|a| a.client == client) {
        ime.deactivate();
        return ime.method_client();
    }
    None
}

/// Sends `enter` to the client's text inputs and remembers the surface.
pub(super) fn enter(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    surface: u32,
) -> io::Result<()> {
    for (&id, object) in objects.iter_mut() {
        if let Object::TextInput(text_input) = object {
            text_input.focus = Some(surface);
            connection.send(id, TI_ENTER, Arguments::new().object(surface))?;
        }
    }
    Ok(())
}

/// Sends `leave` to the client's text inputs; they are disabled with it.
pub(super) fn leave(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    surface: u32,
) -> io::Result<()> {
    for (&id, object) in objects.iter_mut() {
        if let Object::TextInput(text_input) = object {
            text_input.focus = None;
            text_input.enabled = false;
            connection.send(id, TI_LEAVE, Arguments::new().object(surface))?;
        }
    }
    Ok(())
}

/// Requests on text input, input method, and virtual keyboard objects.
pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        // zwp_text_input_manager_v3
        (Some(Object::TextInputManager { .. }), 0) => destroy(connection, objects, id),
        (Some(&Object::TextInputManager { version }), 1) => {
            let new_id = reader.uint()?;
            let seat = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("text input seat is invalid"));
            }
            let focused = {
                let hub = context.input.locked();
                keyboard_target(&hub)
                    .filter(|(c, _)| *c == context.client_id)
                    .map(|(_, s)| s)
            };
            objects.insert(
                new_id,
                Object::TextInput(Box::new(TextInput {
                    focus: focused,
                    version,
                    ..TextInput::default()
                })),
            );
            connection.register_interface(new_id, "zwp_text_input_v3");
            if let Some(surface) = focused {
                connection.send(new_id, TI_ENTER, Arguments::new().object(surface))?;
            }
        }

        // zwp_text_input_v3
        (Some(Object::TextInput(_)), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            text_input_gone(context, id);
        }
        (Some(Object::TextInput(_)), opcode @ 1..=6) => {
            let Some(Object::TextInput(text_input)) = objects.get_mut(&id) else {
                unreachable!("matched a text input");
            };
            match opcode {
                1 => {
                    text_input.pending_enable = Some(true);
                    // `enable` resets the state; requests after it apply.
                    text_input.pending = PendingText::default();
                }
                2 => text_input.pending_enable = Some(false),
                3 => {
                    let text = reader.string()?;
                    let cursor = reader.int()?;
                    let anchor = reader.int()?;
                    let in_text = |offset: i32| {
                        u32::try_from(offset)
                            .ok()
                            .filter(|&offset| text.is_char_boundary(offset as usize))
                    };
                    let (Some(cursor), Some(anchor)) = (in_text(cursor), in_text(anchor)) else {
                        return Err(protocol_error("surrounding text offset is invalid"));
                    };
                    if text.len() > MAX_TEXT_BYTES {
                        return Err(protocol_error("surrounding text is too long"));
                    }
                    text_input.pending.surrounding = Some((text.to_owned(), cursor, anchor));
                }
                4 => text_input.pending.cause = Some(reader.uint()?),
                5 => {
                    let hint = reader.uint()?;
                    let purpose = reader.uint()?;
                    text_input.pending.content_type = Some((hint, purpose));
                }
                _ => {
                    let (x, y) = (reader.int()?, reader.int()?);
                    let (width, height) = (reader.int()?, reader.int()?);
                    text_input.pending.cursor = Some(Rect {
                        x,
                        y,
                        width: width.clamp(0, 16_384) as u32,
                        height: height.clamp(0, 16_384) as u32,
                    });
                }
            }
        }
        (Some(Object::TextInput(_)), 7) => commit_text_input(objects, id, context),
        // set_available_actions (version 2). The input method protocol has
        // no actions to offer, so they are checked and go no further.
        (Some(Object::TextInput(text_input)), 8) if text_input.version >= 2 => {
            let actions = reader.array()?;
            if !actions.len().is_multiple_of(4) {
                return Err(protocol_error_code(
                    error::TEXT_INPUT_INVALID_ACTION,
                    "invalid_action: malformed action array",
                ));
            }
            let mut seen = Vec::new();
            for action in actions.chunks_exact(4) {
                let action = u32::from_ne_bytes([action[0], action[1], action[2], action[3]]);
                // Only `submit` (1) exists; `none` (0) may not be listed.
                if action != 1 || seen.contains(&action) {
                    return Err(protocol_error_code(
                        error::TEXT_INPUT_INVALID_ACTION,
                        "invalid_action: unknown or repeated action",
                    ));
                }
                seen.push(action);
            }
        }
        // show_input_panel (9) and hide_input_panel (10) (version 2): hint
        // the compositor to show or hide the on-screen keyboard.
        (Some(Object::TextInput(text_input)), opcode @ (9 | 10)) if text_input.version >= 2 => {
            let mut hub = context.input.locked();
            if hub
                .ime
                .active
                .as_ref()
                .is_some_and(|a| (a.client, a.text_input) == (context.client_id, id))
            {
                hub.ime.osk_requested = Some(opcode == 9);
            }
        }

        // zwp_input_method_manager_v2
        (Some(Object::InputMethodManager), 0) => {
            let seat = reader.uint()?;
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("input method seat is invalid"));
            }
            connection.register_interface(new_id, "zwp_input_method_v2");
            let live = {
                let mut hub = context.input.locked();
                let free = hub.ime.method.is_none();
                if free {
                    hub.ime.method = Some((context.client_id, new_id));
                    // Started for a field that is already active (the
                    // picker starts `crystal-ime` on demand).
                    if let Some(state) = hub.ime.active.as_ref().map(|a| a.state.clone()) {
                        hub.ime.queue_method(MethodEvent::Activate);
                        hub.ime.queue_method(MethodEvent::State(state));
                        hub.ime.queue_method(MethodEvent::Done);
                    }
                }
                free
            };
            objects.insert(
                new_id,
                Object::InputMethod(Box::new(InputMethod {
                    live,
                    ..InputMethod::default()
                })),
            );
            if !live {
                connection.send(new_id, IM_UNAVAILABLE, Arguments::new())?;
            }
        }
        (Some(Object::InputMethodManager), 1) => destroy(connection, objects, id),

        // zwp_input_method_v2
        (Some(Object::InputMethod(_)), opcode @ 0..=2) => {
            let Some(Object::InputMethod(method)) = objects.get_mut(&id) else {
                unreachable!("matched an input method");
            };
            match opcode {
                0 => {
                    let text = reader.string()?;
                    if text.len() > MAX_TEXT_BYTES {
                        return Err(protocol_error("committed text is too long"));
                    }
                    method.commit = Some(text.to_owned());
                }
                1 => {
                    let text = reader.string()?;
                    let begin = reader.int()?;
                    let end = reader.int()?;
                    if text.len() > MAX_TEXT_BYTES {
                        return Err(protocol_error("preedit text is too long"));
                    }
                    method.preedit = Some((text.to_owned(), begin, end));
                }
                _ => {
                    let before = reader.uint()?;
                    let after = reader.uint()?;
                    method.delete = (before, after);
                }
            }
        }
        (Some(Object::InputMethod(_)), 3) => {
            let _serial = reader.uint()?;
            let Some(Object::InputMethod(method)) = objects.get_mut(&id) else {
                unreachable!("matched an input method");
            };
            let commit = method.commit.take();
            let preedit = method.preedit.take();
            let delete = std::mem::take(&mut method.delete);
            if method.live {
                commit_input_method(context, commit, preedit, delete);
            }
        }
        (Some(Object::InputMethod(_)), 4) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                return Err(protocol_error("input popup surface is invalid"));
            };
            if role.is_some() {
                return Err(protocol_error("input popup surface already has a role"));
            }
            let live = matches!(objects.get(&id), Some(Object::InputMethod(m)) if m.live);
            let mut hub = context.input.locked();
            if live && hub.ime.popups.len() >= MAX_POPUPS {
                return Err(protocol_error("too many input popups"));
            }
            if let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) {
                *role = Some(SurfaceRole::InputPopup);
            }
            if live {
                hub.ime.popups.push((surface, new_id));
            }
            drop(hub);
            objects.insert(new_id, Object::InputPopup { surface });
            connection.register_interface(new_id, "zwp_input_popup_surface_v2");
        }
        (Some(Object::InputMethod(_)), 5) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let live = matches!(objects.get(&id), Some(Object::InputMethod(m)) if m.live);
            {
                let mut hub = context.input.locked();
                if live {
                    if hub.ime.grab.is_some() {
                        return Err(protocol_error("the keyboard is already grabbed"));
                    }
                    hub.ime.grab = Some(new_id);
                    // Released keys stay with whoever saw them pressed.
                    hub.ime.grabbed_keys.clear();
                    let modifiers = [
                        hub.depressed_modifiers,
                        hub.latched_modifiers,
                        hub.locked_modifiers,
                        hub.current_group,
                    ];
                    hub.ime.queue_method(MethodEvent::Modifiers(modifiers));
                }
            }
            objects.insert(new_id, Object::InputMethodGrab { keymap_sent: 0 });
            connection.register_interface(new_id, "zwp_input_method_keyboard_grab_v2");
        }
        (Some(Object::InputMethod(_)), 6) => {
            let live = matches!(objects.get(&id), Some(Object::InputMethod(m)) if m.live);
            objects.remove(&id);
            connection.unregister_interface(id);
            if live {
                let mut hub = context.input.locked();
                hub.ime.method = None;
                hub.ime.grab = None;
                hub.ime.popups.clear();
                hub.ime.free_picker = false;
                hub.ime.to_method.clear();
                hub.ime.grabbed_keys.clear();
            }
        }

        // zwp_input_popup_surface_v2
        (Some(&Object::InputPopup { surface }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            context.input.locked().ime.popup_gone(id);
            if surface != super::surface::NO_SURFACE {
                super::unmap_surface(context, surface);
            }
        }

        // zwp_input_method_keyboard_grab_v2
        (Some(Object::InputMethodGrab { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            let mut hub = context.input.locked();
            if hub.ime.method_client() == Some(context.client_id) && hub.ime.grab == Some(id) {
                hub.ime.grab = None;
            }
        }

        // zwp_virtual_keyboard_manager_v1
        (Some(Object::VirtualKeyboardManager), 0) => {
            let seat = reader.uint()?;
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("virtual keyboard seat is invalid"));
            }
            objects.insert(new_id, Object::VirtualKeyboard { keymap: false });
            connection.register_interface(new_id, "zwp_virtual_keyboard_v1");
            connection.register_fd_event(new_id, 0, 1);
        }

        // zwp_virtual_keyboard_v1
        (Some(Object::VirtualKeyboard { .. }), 0) => {
            let _format = reader.uint()?;
            let _size = reader.uint()?;
            if message.fds.is_empty() {
                return Err(protocol_error(
                    "virtual keyboard keymap without a descriptor",
                ));
            }
            // Keys are read with the compositor's keymap: `crystal-ime`
            // forwards the keys it was given, so the descriptor is only
            // closed.
            drop(message.fds.remove(0));
            objects.insert(id, Object::VirtualKeyboard { keymap: true });
        }
        (Some(&Object::VirtualKeyboard { keymap }), opcode @ 1..=2) => {
            if !keymap {
                return Err(protocol_error_code(
                    error::VIRTUAL_KEYBOARD_NO_KEYMAP,
                    "virtual keyboard has no keymap",
                ));
            }
            let event = if opcode == 1 {
                let _time = reader.uint()?;
                let key = reader.uint()?;
                let state = reader.uint()?;
                RoutedInput::Key {
                    key,
                    pressed: state != 0,
                }
            } else {
                RoutedInput::Modifiers {
                    depressed: reader.uint()?,
                    latched: reader.uint()?,
                    locked: reader.uint()?,
                    group: reader.uint()?,
                }
            };
            let target = {
                let mut hub = context.input.locked();
                let target = keyboard_target(&hub);
                if let Some((client, _)) = target {
                    queue_input(&mut hub, client, event);
                }
                target
            };
            if let Some((client, _)) = target {
                context.bell.ring(client);
            }
        }
        (Some(Object::VirtualKeyboard { .. }), 3) => destroy(connection, objects, id),

        _ => return Err(protocol_error("invalid input method request")),
    }
    Ok(())
}

fn destroy(connection: &mut Connection, objects: &mut HashMap<u32, Object>, id: u32) {
    objects.remove(&id);
    connection.unregister_interface(id);
}

/// A destroyed text input stops being served.
fn text_input_gone(context: &ClientContext, id: u32) {
    let ring = {
        let mut hub = context.input.locked();
        if hub
            .ime
            .active
            .as_ref()
            .is_some_and(|a| (a.client, a.text_input) == (context.client_id, id))
        {
            hub.ime.deactivate();
            hub.ime.method_client()
        } else {
            None
        }
    };
    if let Some(client) = ring {
        context.bell.ring(client);
    }
}

/// `zwp_text_input_v3.commit`: applies the pending state, then activates,
/// updates, or deactivates the input method.
fn commit_text_input(objects: &mut HashMap<u32, Object>, id: u32, context: &ClientContext) {
    let Some(Object::TextInput(text_input)) = objects.get_mut(&id) else {
        return;
    };
    text_input.serial = text_input.serial.wrapping_add(1);
    match text_input.pending_enable.take() {
        Some(true) => {
            text_input.enabled = true;
            text_input.state = TextState::default();
        }
        Some(false) => {
            text_input.enabled = false;
            text_input.state = TextState::default();
        }
        None => {}
    }
    let pending = std::mem::take(&mut text_input.pending);
    if let Some(surrounding) = pending.surrounding {
        text_input.state.surrounding = Some(surrounding);
    }
    if let Some(cause) = pending.cause {
        text_input.state.cause = cause;
    }
    if let Some((hint, purpose)) = pending.content_type {
        text_input.state.hint = hint;
        text_input.state.purpose = purpose;
    }
    if let Some(cursor) = pending.cursor {
        text_input.state.cursor = Some(cursor);
    }
    let enabled = text_input.enabled;
    let focus = text_input.focus;
    let state = text_input.state.clone();
    let serial = text_input.serial;
    let client = context.client_id;
    // The cursor in the shown surface: its window geometry is cropped.
    let cursor = focus.and_then(|surface| {
        let offset = context
            .surface_offsets
            .get(&surface)
            .copied()
            .unwrap_or((0, 0));
        state.cursor.map(|rect| Rect {
            x: rect.x - offset.0,
            y: rect.y - offset.1,
            ..rect
        })
    });
    let output = super::unpack_size(context.output_size.load(Ordering::Acquire));
    let mut surfaces = context.shared.locked();
    let mut hub = context.input.locked();
    let focused = keyboard_target(&hub);
    let serves = enabled && focus.is_some_and(|surface| focused == Some((client, surface)));
    let was_active = hub
        .ime
        .active
        .as_ref()
        .is_some_and(|a| (a.client, a.text_input) == (client, id));
    if serves {
        let surface = focus.unwrap_or_default();
        let unchanged = hub.ime.active.as_ref().is_some_and(|a| {
            (a.client, a.text_input, a.surface) == (client, id, surface)
                && a.state == state
                && a.cursor == cursor
        });
        if !was_active {
            hub.ime.deactivate();
            hub.ime.free_picker = false;
            hub.ime.queue_method(MethodEvent::Activate);
        }
        hub.ime.active = Some(Active {
            client,
            text_input: id,
            surface,
            state: state.clone(),
            serial,
            cursor,
        });
        if !was_active || !unchanged {
            hub.ime.queue_method(MethodEvent::State(state));
            hub.ime.queue_method(MethodEvent::Done);
        }
    } else if was_active {
        hub.ime.deactivate();
    }
    let phone = hub.wm.is_phone();
    let InputHub { ime, .. } = &mut *hub;
    place_popups(ime, &mut surfaces, output, phone, true);
    let ring = hub
        .ime
        .method_client()
        .filter(|_| !hub.ime.to_method.is_empty());
    drop(hub);
    drop(surfaces);
    if let Some(client) = ring {
        context.bell.ring(client);
    }
}

/// `zwp_input_method_v2.commit`: hands the pending changes to the active
/// text input.
fn commit_input_method(
    context: &ClientContext,
    commit: Option<String>,
    preedit: Option<(String, i32, i32)>,
    delete: (u32, u32),
) {
    let target = {
        let mut hub = context.input.locked();
        if hub.ime.method_client() != Some(context.client_id) {
            return;
        }
        let Some(active) = hub.ime.active.clone() else {
            // A pick from the free picker is copied.
            if hub.ime.free_picker
                && let Some(text) = commit.filter(|text| !text.is_empty())
            {
                drop(hub);
                let mut clipboard = context.clipboard.locked();
                clipboard.record_text(text.clone());
                clipboard.set_compositor_selection(Arc::from(text));
                drop(clipboard);
                context.bell.ring_clients();
            }
            return;
        };
        let text_input = active.text_input;
        if let Some((text, begin, end)) = preedit {
            let len = text.len() as i32;
            let (begin, end) = if (0..=len).contains(&begin) && (0..=len).contains(&end) {
                (begin, end)
            } else {
                (-1, -1)
            };
            hub.ime.queue_input_event(
                active.client,
                InputEvent::Preedit {
                    text_input,
                    text,
                    begin,
                    end,
                },
            );
        }
        if let Some(text) = commit {
            hub.ime
                .queue_input_event(active.client, InputEvent::Commit { text_input, text });
        }
        if delete != (0, 0) {
            hub.ime.queue_input_event(
                active.client,
                InputEvent::Delete {
                    text_input,
                    before: delete.0,
                    after: delete.1,
                },
            );
        }
        hub.ime.queue_input_event(
            active.client,
            InputEvent::Done {
                text_input,
                serial: active.serial,
            },
        );
        active.client
    };
    context.bell.ring(target);
}

/// Sends what the hub holds for this connection: text input events to an
/// app, and input method, grab, and popup events to `crystal-ime`.
pub(super) fn send_pending(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    keymap: &Mutex<Option<Keymap>>,
) -> io::Result<()> {
    let (inputs, method) = {
        let mut hub = context.input.locked();
        let inputs = hub.ime.to_inputs.remove(&context.client_id);
        let method = if hub.ime.method_client() == Some(context.client_id) {
            std::mem::take(&mut hub.ime.to_method)
        } else {
            VecDeque::new()
        };
        (inputs, method)
    };
    for event in inputs.into_iter().flatten() {
        let (id, opcode, args) = match event {
            InputEvent::Preedit {
                text_input,
                text,
                begin,
                end,
            } => (
                text_input,
                TI_PREEDIT_STRING,
                Arguments::new()
                    .optional_string(Some(text.as_str()).filter(|t| !t.is_empty()))
                    .int(begin)
                    .int(end),
            ),
            InputEvent::Commit { text_input, text } => (
                text_input,
                TI_COMMIT_STRING,
                Arguments::new().optional_string(Some(text.as_str())),
            ),
            InputEvent::Delete {
                text_input,
                before,
                after,
            } => (
                text_input,
                TI_DELETE_SURROUNDING_TEXT,
                Arguments::new().uint(before).uint(after),
            ),
            InputEvent::Done { text_input, serial } => {
                (text_input, TI_DONE, Arguments::new().uint(serial))
            }
        };
        if matches!(objects.get(&id), Some(Object::TextInput(t)) if t.enabled) {
            connection.send(id, opcode, args)?;
        }
    }
    let method_id = objects
        .iter()
        .find_map(|(&id, object)| matches!(object, Object::InputMethod(m) if m.live).then_some(id));
    let grab = objects
        .iter()
        .find_map(|(&id, object)| matches!(object, Object::InputMethodGrab { .. }).then_some(id));
    if let Some(grab) = grab {
        send_grab_keymap(connection, objects, grab, keymap)?;
    }
    for event in method {
        match event {
            MethodEvent::Activate | MethodEvent::Deactivate | MethodEvent::Done => {
                let Some(method) = method_id else { continue };
                let opcode = match event {
                    MethodEvent::Activate => IM_ACTIVATE,
                    MethodEvent::Deactivate => IM_DEACTIVATE,
                    _ => IM_DONE,
                };
                connection.send(method, opcode, Arguments::new())?;
            }
            MethodEvent::State(state) => {
                let Some(method) = method_id else { continue };
                if let Some((text, cursor, anchor)) =
                    state.surrounding.as_ref().filter(|_| !state.secret())
                {
                    connection.send(
                        method,
                        IM_SURROUNDING_TEXT,
                        Arguments::new().string(text).uint(*cursor).uint(*anchor),
                    )?;
                }
                connection.send(
                    method,
                    IM_TEXT_CHANGE_CAUSE,
                    Arguments::new().uint(state.cause),
                )?;
                connection.send(
                    method,
                    IM_CONTENT_TYPE,
                    Arguments::new().uint(state.hint).uint(state.purpose),
                )?;
            }
            MethodEvent::Key { key, pressed } => {
                let Some(grab) = grab else { continue };
                let serial = next_serial(context);
                connection.send(
                    grab,
                    1,
                    Arguments::new()
                        .uint(serial)
                        .uint(super::now_msec())
                        .uint(key)
                        .uint(u32::from(pressed)),
                )?;
            }
            MethodEvent::Modifiers([depressed, latched, locked, group]) => {
                let Some(grab) = grab else { continue };
                let serial = next_serial(context);
                connection.send(
                    grab,
                    2,
                    Arguments::new()
                        .uint(serial)
                        .uint(depressed)
                        .uint(latched)
                        .uint(locked)
                        .uint(group),
                )?;
            }
            MethodEvent::PopupRect { popup, rect } => {
                if matches!(objects.get(&popup), Some(Object::InputPopup { .. })) {
                    connection.send(
                        popup,
                        0,
                        Arguments::new()
                            .int(rect.x)
                            .int(rect.y)
                            .int(rect.width as i32)
                            .int(rect.height as i32),
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// The grab gets the seat's keymap and repeat rate when it starts and
/// whenever they change.
fn send_grab_keymap(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    grab: u32,
    keymap: &Mutex<Option<Keymap>>,
) -> io::Result<()> {
    let Some(Object::InputMethodGrab { keymap_sent }) = objects.get_mut(&grab) else {
        return Ok(());
    };
    let guard = keymap.locked();
    let Some(keymap) = guard.as_ref().filter(|k| k.generation != *keymap_sent) else {
        return Ok(());
    };
    let file = keymap.file.try_clone()?;
    let (format, size, repeat, generation) =
        (keymap.format, keymap.size, keymap.repeat, keymap.generation);
    drop(guard);
    connection.send_fd(
        grab,
        0,
        Arguments::new().uint(format).uint(size),
        file.as_fd(),
    )?;
    connection.send(grab, 3, Arguments::new().int(repeat.0).int(repeat.1))?;
    *keymap_sent = generation;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn popups_open_below_the_cursor_and_flip_above_at_the_bottom() {
        let output = (1000, 800);
        assert_eq!(
            popup_position(rect(100, 100, 2, 20), (200, 50), output),
            (100, 124)
        );
        // No room below: above the cursor.
        assert_eq!(
            popup_position(rect(100, 760, 2, 20), (200, 50), output),
            (100, 706)
        );
        // Kept on the output sideways.
        assert_eq!(
            popup_position(rect(950, 100, 2, 20), (200, 50), output),
            (800, 124)
        );
        // Room neither above nor below: pinned to the bottom edge.
        assert_eq!(
            popup_position(rect(0, 10, 2, 20), (200, 790), output),
            (0, 10)
        );
    }
}
