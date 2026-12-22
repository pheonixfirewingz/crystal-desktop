//! Clipboard history, selections, primary selection, and drag-and-drop.

use super::{
    Bell, CLIPBOARD_THUMB, ClientContext, MAX_CLIPBOARD_ENTRY_BYTES, MAX_CLIPBOARD_HISTORY,
    MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_IMAGES, MAX_PROCESS_DEPTH, Object, SHELL_CLIENT,
    clipboard_send, next_serial, to_fixed,
};
use crate::sync::Locked;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::poll::PollFd;
use crystal_wayland::{Arguments, Connection};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What a history entry holds (`clipboard_item`'s `kind`).
pub(super) const CLIP_TEXT: u32 = 0;
pub(super) const CLIP_FILES: u32 = 1;
pub(super) const CLIP_IMAGE: u32 = 2;
pub(super) const MAX_CLIPBOARD_WIRE_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClipboardEntry {
    pub(super) id: u64,
    /// The text, or for files and images what the panel shows.
    pub(super) text: Arc<str>,
    pub(super) pinned: bool,
    /// [`CLIP_TEXT`], [`CLIP_FILES`], or [`CLIP_IMAGE`].
    pub(super) kind: u32,
    /// Files and images: the types offered when pasted and their bytes.
    pub(super) data: Option<ClipboardData>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClipboardData {
    pub(super) mime_types: Vec<String>,
    pub(super) bytes: Arc<[u8]>,
    /// Images: thumbnail width, height, and premultiplied ARGB pixels.
    pub(super) thumb: Option<Arc<(u32, u32, Vec<u8>)>>,
}

#[derive(Clone)]
pub(super) struct SelectionDescriptor {
    /// `0` when served directly from the compositor's clipboard history.
    pub(super) client: u64,
    pub(super) source: u32,
    pub(super) mime_types: Vec<String>,
    pub(super) actions: u32,
    pub(super) compositor_text: Option<Arc<str>>,
    /// Bytes served for every offered type when the history holds an image
    /// or files (`compositor_text` is `None` then).
    pub(super) compositor_bytes: Option<Arc<[u8]>>,
}

#[derive(Clone)]
pub(super) struct DragDescriptor {
    pub(super) source: Option<SelectionDescriptor>,
    pub(super) origin_client: u64,
    pub(super) origin_surface: u32,
    pub(super) icon_surface: Option<u32>,
    /// The icon's top left relative to the pointer (`wl_surface.offset`).
    pub(super) icon_offset: (i32, i32),
    pub(super) target: Option<(u64, u32)>,
    pub(super) dropped: bool,
    /// The origin client's toplevel that follows the pointer
    /// (`xdg_toplevel_drag_v1.attach`).
    pub(super) toplevel: Option<DraggedToplevel>,
    /// Ctrl is held: a drop copies wherever both sides allow a copy. The
    /// target's own modifiers cannot tell, as it lacks keyboard focus.
    pub(super) copy: bool,
}

/// `wl_data_device_manager.dnd_action` copy and move.
const DND_COPY: u32 = 1;

/// Whether the modifier mask holds Control (the standard XKB mapping).
pub(super) const fn ctrl_held(depressed_modifiers: u32) -> bool {
    depressed_modifiers & 4 != 0
}

/// The action a drag settles on: a copy while `copy` (Ctrl) is held and
/// both sides allow one; else the target's preferred action when the
/// source offers it; else the lowest action both offer (0 for none).
pub(super) fn dnd_action(source: u32, target: u32, preferred: u32, copy: bool) -> u32 {
    let both = source & target;
    if copy && both & DND_COPY != 0 {
        DND_COPY
    } else if preferred & both != 0 {
        preferred
    } else {
        both.isolate_lowest_one()
    }
}

/// Ctrl went down or up during a drag: the drop target's offer settles its
/// action again.
pub(super) fn set_drag_copy(clipboard: &mut ClipboardHub, copy: bool) {
    let Some(drag) = clipboard.drag.as_mut().filter(|drag| !drag.dropped) else {
        return;
    };
    if drag.copy == copy {
        return;
    }
    drag.copy = copy;
    if let Some((client, _)) = drag.target {
        clipboard
            .queues
            .entry(client)
            .or_default()
            .push_back(ClipboardEvent::DragActions);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DraggedToplevel {
    pub(super) surface: u32,
    /// The pointer's offset from the window geometry's top-left corner.
    pub(super) offset: (i32, i32),
}

/// A toplevel's own icon (`xdg_toplevel_icon_v1`), resolved when it is set.
#[derive(Debug, PartialEq, Eq)]
pub struct WindowIcon {
    /// The stock icon name; the shell resolves it from the icon theme.
    pub name: Option<String>,
    /// Side of `pixels` (0 without pixel data), at most
    /// [`crate::inner::TOPLEVEL_ICON_PIXELS`].
    pub size: u32,
    /// Premultiplied ARGB.
    pub pixels: Arc<[u32]>,
    /// [`crate::inner::TITLEBAR_ICON_PIXELS`] square, when there is pixel data.
    pub titlebar: Option<Arc<[u32]>>,
}

pub(super) enum ClipboardEvent {
    Selection(Option<SelectionDescriptor>),
    Cancelled {
        source: u32,
    },
    Send {
        source: u32,
        mime_type: String,
        fd: OwnedFd,
    },
    DragEnter {
        source: Option<SelectionDescriptor>,
        surface: u32,
        x: f64,
        y: f64,
    },
    DragLeave,
    DragMotion {
        x: f64,
        y: f64,
    },
    DragDrop,
    /// The drag's copy state changed: the target's drag offer settles its
    /// action again.
    DragActions,
    Target {
        source: u32,
        mime_type: Option<String>,
    },
    Action {
        source: u32,
        action: u32,
    },
    DropPerformed {
        source: u32,
    },
    Finished {
        source: u32,
    },
    PrimarySelection(Option<SelectionDescriptor>),
    PrimaryCancelled {
        source: u32,
    },
    PrimarySend {
        source: u32,
        mime_type: String,
        fd: OwnedFd,
    },
}

#[derive(Default)]
pub(super) struct ClipboardHub {
    pub(super) devices: HashSet<u64>,
    pub(super) primary_devices: HashSet<u64>,
    /// One per served client ([`ClipboardHub::push`]).
    pub(super) queues: HashMap<u64, VecDeque<ClipboardEvent>>,
    pub(super) selection: Option<SelectionDescriptor>,
    pub(super) primary_selection: Option<SelectionDescriptor>,
    pub(super) drag: Option<DragDescriptor>,
    pub(super) history: Vec<ClipboardEntry>,
    pub(super) next_entry_id: u64,
    pub(super) history_generation: u64,
    /// Most recently captured text for a client-owned selection, so closing
    /// the copying app preserves the clipboard instead of wiping it.
    pub(super) last_captured: Option<(u64, u32, Arc<str>)>,
    /// A selection marked secret (`PASSWORD_MANAGER_HINT`): its client,
    /// source, and when Crystal withdraws it. A secret is never recorded,
    /// captured, or kept after its source goes away.
    pub(super) secret: Option<(u64, u32, Instant)>,
    /// Capture threads running ([`spawn_clipboard_capture`]).
    pub(super) captures_running: usize,
    /// The newest copy made while every capture slot was busy.
    pub(super) waiting_capture: Option<ClipboardCapture>,
    /// Pastes of compositor-held data that their apps still read.
    pub(super) sends: clipboard_send::Sends,
}

impl ClipboardHub {
    /// Queues `event` for `client`, or drops it (closing its descriptor)
    /// when the client is gone: only a served client has a queue, which its
    /// own thread makes in [`send_pending_clipboard`].
    pub(super) fn push(&mut self, client: u64, event: ClipboardEvent) {
        if let Some(queue) = self.queues.get_mut(&client) {
            queue.push_back(event);
        }
    }

    /// When the secret selection `client_id` owns must be withdrawn.
    pub(super) fn secret_deadline(&self, client_id: u64) -> Option<Instant> {
        self.secret
            .filter(|&(client, _, _)| client == client_id)
            .map(|(_, _, at)| at)
    }

    /// Withdraws `client_id`'s secret selection once its lifetime is over:
    /// the source is cancelled and every peer sees an empty clipboard.
    /// Answers whether peers must be woken.
    pub(super) fn expire_secret(&mut self, client_id: u64, now: Instant) -> bool {
        let Some((client, source, at)) = self.secret else {
            return false;
        };
        if client != client_id || now < at {
            return false;
        }
        self.secret = None;
        let current = self
            .selection
            .as_ref()
            .is_some_and(|s| s.client == client && s.source == source);
        if !current {
            return false;
        }
        self.push(client, ClipboardEvent::Cancelled { source });
        self.promote_or_clear_client_selection(client, Some(source));
        true
    }

    pub(super) fn record_text(&mut self, text: String) -> Option<u64> {
        if text.is_empty() || text.len() > MAX_CLIPBOARD_ENTRY_BYTES {
            return None;
        }
        self.record(Arc::from(text), CLIP_TEXT, None)
    }

    /// Records copied files or an image; an equal entry moves to the top.
    pub(super) fn record(
        &mut self,
        text: Arc<str>,
        kind: u32,
        data: Option<ClipboardData>,
    ) -> Option<u64> {
        let mut pinned = false;
        if let Some(pos) = self.history.iter().position(|e| {
            e.kind == kind
                && match (&e.data, &data) {
                    (Some(a), Some(b)) => a.bytes == b.bytes,
                    (None, None) => e.text == text,
                    _ => false,
                }
        }) {
            pinned = self.history.remove(pos).pinned;
        }
        self.next_entry_id = self.next_entry_id.wrapping_add(1).max(1);
        let id = self.next_entry_id;
        self.history.insert(
            0,
            ClipboardEntry {
                id,
                text,
                pinned,
                kind,
                data,
            },
        );
        while self.history.iter().filter(|e| e.kind == CLIP_IMAGE).count() > MAX_CLIPBOARD_IMAGES {
            let oldest = self
                .history
                .iter()
                .rposition(|e| e.kind == CLIP_IMAGE && !e.pinned)
                .or_else(|| self.history.iter().rposition(|e| e.kind == CLIP_IMAGE));
            if let Some(index) = oldest {
                self.history.remove(index);
            }
        }
        while self.history.len() > MAX_CLIPBOARD_HISTORY {
            if let Some(idx) = self.history.iter().rposition(|e| !e.pinned) {
                self.history.remove(idx);
            } else {
                self.history.pop();
            }
        }
        self.history_generation = self.history_generation.wrapping_add(1);
        Some(id)
    }

    /// Puts a history entry back on the clipboard, served by the compositor.
    pub(super) fn set_compositor_entry(&mut self, entry: &ClipboardEntry) {
        match &entry.data {
            None => self.set_compositor_selection(Arc::clone(&entry.text)),
            Some(data) => {
                self.set_compositor_selection(Arc::clone(&entry.text));
                if let Some(selection) = self.selection.as_mut() {
                    selection.mime_types.clone_from(&data.mime_types);
                    selection.compositor_text = None;
                    selection.compositor_bytes = Some(Arc::clone(&data.bytes));
                    let selection = selection.clone();
                    for queue in self.queues.values_mut() {
                        if let Some(ClipboardEvent::Selection(Some(last))) = queue.back_mut()
                            && last.client == 0
                        {
                            *last = selection.clone();
                        }
                    }
                }
            }
        }
    }

    pub(super) fn set_compositor_selection(&mut self, text: Arc<str>) {
        if let Some(previous) = self.selection.as_ref()
            && previous.client != 0
        {
            self.push(
                previous.client,
                ClipboardEvent::Cancelled {
                    source: previous.source,
                },
            );
        }
        let selection = SelectionDescriptor {
            client: 0,
            source: 0,
            mime_types: vec![
                "text/plain;charset=utf-8".into(),
                "UTF8_STRING".into(),
                "text/plain".into(),
            ],
            actions: 0,
            compositor_text: Some(text),
            compositor_bytes: None,
        };
        self.selection = Some(selection.clone());
        let peers = self.devices.iter().copied().collect::<Vec<_>>();
        for peer in peers {
            self.push(peer, ClipboardEvent::Selection(Some(selection.clone())));
        }
    }

    pub(super) fn promote_or_clear_client_selection(
        &mut self,
        client_id: u64,
        source_filter: Option<u32>,
    ) {
        let Some(current) = self.selection.as_ref() else {
            return;
        };
        if current.client != client_id
            || source_filter.is_some_and(|source| current.source != source)
        {
            return;
        }
        let current_source = current.source;
        if self
            .secret
            .is_some_and(|(client, source, _)| client == client_id && source == current_source)
        {
            self.secret = None;
        } else if let Some((cap_client, cap_source, text)) = self.last_captured.as_ref()
            && *cap_client == client_id
            && *cap_source == current_source
        {
            let text = Arc::clone(text);
            self.selection = None;
            self.set_compositor_selection(text);
            return;
        }
        self.selection = None;
        let peers = self.devices.iter().copied().collect::<Vec<_>>();
        for peer in peers {
            self.push(peer, ClipboardEvent::Selection(None));
        }
    }

    pub(super) fn clear_primary_selection(&mut self, client_id: u64, source_filter: Option<u32>) {
        let Some(current) = self.primary_selection.as_ref() else {
            return;
        };
        if current.client != client_id
            || source_filter.is_some_and(|source| current.source != source)
        {
            return;
        }
        self.primary_selection = None;
        let peers = self.primary_devices.iter().copied().collect::<Vec<_>>();
        for peer in peers {
            self.push(peer, ClipboardEvent::PrimarySelection(None));
        }
    }
}

pub(super) fn route_drag_motion(clipboard: &mut ClipboardHub, hit: Option<(u64, u32, f64, f64)>) {
    let Some(drag) = clipboard.drag.as_ref() else {
        return;
    };
    let source = drag.source.clone();
    let previous = drag.target;
    let eligible =
        hit.filter(|(client, _, _, _)| source.is_some() || *client == drag.origin_client);
    let next = eligible.map(|(client, surface, _, _)| (client, surface));
    if previous != next {
        if let Some((client, _)) = previous {
            clipboard.push(client, ClipboardEvent::DragLeave);
            if let Some(source) = source.as_ref() {
                clipboard.push(
                    source.client,
                    ClipboardEvent::Target {
                        source: source.source,
                        mime_type: None,
                    },
                );
                clipboard.push(
                    source.client,
                    ClipboardEvent::Action {
                        source: source.source,
                        action: 0,
                    },
                );
            }
        }
        if let Some((client, surface, x, y)) = eligible {
            clipboard.push(
                client,
                ClipboardEvent::DragEnter {
                    source: source.clone(),
                    surface,
                    x,
                    y,
                },
            );
        }
        if let Some(drag) = clipboard.drag.as_mut() {
            drag.target = next;
        }
    } else if let Some((client, _, x, y)) = eligible {
        clipboard.push(client, ClipboardEvent::DragMotion { x, y });
    }
}

pub(super) fn cancel_drag(clipboard: &mut ClipboardHub) {
    let Some(drag) = clipboard.drag.take() else {
        return;
    };
    if let Some((client, _)) = drag.target {
        clipboard.push(client, ClipboardEvent::DragLeave);
    }
    if let Some(source) = drag.source {
        clipboard.push(
            source.client,
            ClipboardEvent::Cancelled {
                source: source.source,
            },
        );
    }
}

pub(super) fn is_terminal_app_id(app_id: &str) -> bool {
    let lower = app_id.to_ascii_lowercase();
    [
        "onyx",
        "alacritty",
        "foot",
        "kitty",
        "wezterm",
        "ghostty",
        "konsole",
        "terminal",
        "terminator",
        "tilix",
        "urxvt",
        "xterm",
    ]
    .iter()
    .any(|name| lower.contains(name))
}

/// Whether the client may set the clipboard: it has keyboard focus, already
/// owns the clipboard (so a password manager can clear its own copy), is
/// the shell, or runs under the focused window's process (`pass -c` typed
/// into a focused terminal). Reading always needs focus.
pub(super) fn may_set_selection(context: &ClientContext<'_>) -> bool {
    let client = context.client_id;
    if client == SHELL_CLIENT
        || context
            .clipboard
            .locked()
            .selection
            .as_ref()
            .is_some_and(|current| current.client == client)
    {
        return true;
    }
    let (own, focused) = {
        let input = context.input.locked();
        let Some((focus_client, _)) = input.keyboard_focus else {
            return false;
        };
        if focus_client == client {
            return true;
        }
        (
            input.client_pids.get(&client).copied(),
            input.client_pids.get(&focus_client).copied(),
        )
    };
    let (Some(own), Some(focused)) = (own, focused) else {
        return false;
    };
    descends_from(own, focused, crystal_sys::process::parent_pid)
}

/// Whether process `pid` is a descendant of `ancestor` (not itself).
pub(super) fn descends_from(pid: u32, ancestor: u32, parent: impl Fn(u32) -> Option<u32>) -> bool {
    let mut current = pid;
    for _ in 0..MAX_PROCESS_DEPTH {
        match parent(current) {
            Some(next) if next == ancestor => return true,
            Some(next) if next > 1 && next != current => current = next,
            _ => return false,
        }
    }
    false
}

/// Turns captured `text/uri-list` bytes into a files entry when every URI
/// is a local file; anything else is kept as its text.
pub(super) fn files_entry(text: &str) -> Option<(Arc<str>, ClipboardData)> {
    let uris: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    if uris.is_empty() || !uris.iter().all(|uri| uri.starts_with("file://")) {
        return None;
    }
    let name = |uri: &str| {
        let leaf = uri.trim_end_matches('/').rsplit('/').next().unwrap_or(uri);
        percent_decoded(leaf)
    };
    let label = match uris.as_slice() {
        [one] => name(one),
        [first, rest @ ..] => format!("{} and {} more", name(first), rest.len()),
        [] => String::new(),
    };
    let mut bytes = uris.join("\r\n");
    bytes.push_str("\r\n");
    Some((
        Arc::from(label),
        ClipboardData {
            mime_types: vec!["text/uri-list".into(), "text/plain;charset=utf-8".into()],
            bytes: Arc::from(bytes.into_bytes()),
            thumb: None,
        },
    ))
}

/// `%XX` escapes decoded; invalid ones and non-UTF-8 results kept as given.
pub(super) fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = bytes.get(index + 1..index + 3)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// A copied PNG as an image entry with its thumbnail.
pub(super) fn image_entry(bytes: Vec<u8>) -> Option<(Arc<str>, ClipboardData)> {
    let image = crystal_renderer::decode_png(std::io::Cursor::new(&bytes)).ok()?;
    let fit = (f64::from(CLIPBOARD_THUMB) / f64::from(image.width.max(1)))
        .min(f64::from(CLIPBOARD_THUMB) / f64::from(image.height.max(1)))
        .min(1.0);
    let width = ((f64::from(image.width) * fit).round() as u32).max(1);
    let height = ((f64::from(image.height) * fit).round() as u32).max(1);
    let pixels = crystal_renderer::scale_argb_contain(&image, width, height);
    let thumb: Vec<u8> = pixels.iter().flat_map(|px| px.to_le_bytes()).collect();
    Some((
        Arc::from(format!("Image · {} × {}", image.width, image.height)),
        ClipboardData {
            mime_types: vec!["image/png".into()],
            bytes: Arc::from(bytes),
            thumb: Some(Arc::new((width, height, thumb))),
        },
    ))
}

/// Maximum number of concurrent clipboard capture threads.
const MAX_CLIPBOARD_CAPTURE_THREADS: usize = 2;

/// A copied selection about to be read into the history.
pub(super) struct ClipboardCapture {
    pub(super) reader: File,
    /// The owning client and its source.
    pub(super) source: (u64, u32),
    pub(super) mime_type: String,
}

/// A running capture thread's claim on one of the capture slots.
struct CaptureSlot {
    clipboard: Arc<Mutex<ClipboardHub>>,
    held: bool,
}

impl CaptureSlot {
    /// The capture that waited for a slot, or `None` after giving this one up.
    fn next(&mut self) -> Option<ClipboardCapture> {
        let mut hub = self.clipboard.locked();
        let waiting = hub.waiting_capture.take();
        if waiting.is_none() {
            hub.captures_running -= 1;
            self.held = false;
        }
        waiting
    }
}

impl Drop for CaptureSlot {
    fn drop(&mut self) {
        // Only a panic while capturing gets here with the slot held.
        if self.held {
            self.clipboard.locked().captures_running -= 1;
        }
    }
}

/// Reads `capture` into the history on a thread. While every slot is busy
/// (a slow app can hold one for 2 s) the newest copy waits for the next free
/// one, replacing an older copy that still waits. `hub` is the locked
/// `clipboard`.
pub(super) fn spawn_clipboard_capture(
    hub: &mut ClipboardHub,
    capture: ClipboardCapture,
    clipboard: &Arc<Mutex<ClipboardHub>>,
    bell: &Arc<Bell>,
) {
    if hub.captures_running >= MAX_CLIPBOARD_CAPTURE_THREADS {
        hub.waiting_capture = Some(capture);
        return;
    }
    hub.captures_running += 1;
    let (clipboard, bell) = (Arc::clone(clipboard), Arc::clone(bell));
    let spawned = std::thread::Builder::new()
        .name("clipboard-capture".into())
        .spawn(move || {
            // Made here, not outside: dropping it locks the hub.
            let mut slot = CaptureSlot {
                clipboard,
                held: true,
            };
            let mut next = Some(capture);
            while let Some(capture) = next {
                record_capture(capture, &slot.clipboard, &bell);
                next = slot.next();
            }
        });
    if spawned.is_err() {
        hub.captures_running -= 1;
    }
}

/// Reads one copied selection (at most 2 s) and records it.
fn record_capture(capture: ClipboardCapture, clipboard: &Mutex<ClipboardHub>, bell: &Bell) {
    let ClipboardCapture {
        mut reader,
        source: (client_id, source),
        mime_type,
    } = capture;
    use std::io::Read;
    let deadline = Instant::now() + Duration::from_secs(2);
    let limit = if mime_type == "image/png" {
        MAX_CLIPBOARD_IMAGE_BYTES
    } else {
        MAX_CLIPBOARD_ENTRY_BYTES
    };
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if bytes.len() + n > limit {
                    return;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return;
                };
                let mut fds = [PollFd::readable(reader.as_fd())];
                match crystal_sys::poll::wait(&mut fds, Some(remaining)) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
            }
            Err(_) => return,
        }
    }
    if mime_type == "image/png" {
        let Some((label, data)) = image_entry(bytes) else {
            return;
        };
        let recorded = clipboard
            .locked()
            .record(label, CLIP_IMAGE, Some(data))
            .is_some();
        if recorded {
            bell.ring_clients();
        }
        return;
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };
    if text.is_empty() {
        return;
    }
    if mime_type == "text/uri-list"
        && let Some((label, data)) = files_entry(&text)
    {
        let recorded = clipboard
            .locked()
            .record(label, CLIP_FILES, Some(data))
            .is_some();
        if recorded {
            bell.ring_clients();
        }
        return;
    }
    let mut hub = clipboard.locked();
    let arc: Arc<str> = Arc::from(text.as_str());
    let still_current = hub
        .selection
        .as_ref()
        .is_some_and(|s| s.client == client_id && s.source == source);
    if still_current {
        hub.last_captured = Some((client_id, source, Arc::clone(&arc)));
    }
    let recorded = hub.record_text(text).is_some();
    drop(hub);
    if recorded {
        bell.ring_clients();
    }
}

pub(super) fn send_selection_offer(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    selection: Option<SelectionDescriptor>,
) -> io::Result<()> {
    let Some((device, device_version)) = objects.iter().find_map(|(id, object)| match object {
        Object::DataDevice { version } => Some((*id, *version)),
        _ => None,
    }) else {
        return Ok(());
    };
    let Some(selection) = selection else {
        connection.send(device, 5, Arguments::new().object(0))?;
        return Ok(());
    };
    while objects.contains_key(&context.next_server_id) {
        context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    }
    let offer = context.next_server_id;
    context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    connection.register_interface(offer, "wl_data_offer");
    connection.register_fd_event(offer, 1, 1);
    objects.insert(
        offer,
        Object::DataOffer {
            version: device_version,
            source_client: selection.client,
            source: selection.source,
            mime_types: selection.mime_types.clone(),
            drag: false,
            accepted: None,
            source_actions: 0,
            target_actions: 0,
            preferred_action: 0,
            chosen_action: 0,
            dropped: false,
            left: false,
            finished: false,
            compositor_text: selection.compositor_text,
            compositor_bytes: selection.compositor_bytes,
        },
    );
    connection.send(device, 0, Arguments::new().new_id(offer))?;
    for mime_type in selection.mime_types {
        connection.send(offer, 0, Arguments::new().string(&mime_type))?;
    }
    connection.send(device, 5, Arguments::new().object(offer))?;
    Ok(())
}

pub(super) fn send_primary_selection_offer(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    selection: Option<SelectionDescriptor>,
) -> io::Result<()> {
    let Some(device) = objects
        .iter()
        .find_map(|(id, object)| matches!(object, Object::PrimarySelectionDevice).then_some(*id))
    else {
        return Ok(());
    };
    let Some(selection) = selection else {
        connection.send(device, 1, Arguments::new().object(0))?;
        return Ok(());
    };
    while objects.contains_key(&context.next_server_id) {
        context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    }
    let offer = context.next_server_id;
    context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    connection.register_fd_event(offer, 0, 1);
    objects.insert(
        offer,
        Object::PrimarySelectionOffer {
            source_client: selection.client,
            source: selection.source,
            mime_types: selection.mime_types.clone(),
        },
    );
    connection.register_interface(offer, "zwp_primary_selection_offer_v1");
    connection.send(device, 0, Arguments::new().new_id(offer))?;
    for mime_type in selection.mime_types {
        connection.send(offer, 0, Arguments::new().string(&mime_type))?;
    }
    connection.send(device, 1, Arguments::new().object(offer))?;
    Ok(())
}

pub(super) fn send_pending_clipboard(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let events = context
        .clipboard
        .locked()
        .queues
        .entry(context.client_id)
        .or_default()
        .drain(..)
        .collect::<Vec<_>>();
    for event in events {
        if let ClipboardEvent::DragMotion { x, y } = event {
            // Behind: only the latest position matters.
            context.held_input.drag = Some((x, y));
            if connection.has_queued_output() {
                continue;
            }
        }
        send_held_drag_motion(connection, objects, context)?;
        match event {
            ClipboardEvent::Selection(selection) => {
                send_selection_offer(connection, objects, context, selection)?;
            }
            ClipboardEvent::Send {
                source,
                mime_type,
                fd,
            } => {
                // A source that never reads loses new pastes instead of its
                // connection.
                if matches!(objects.get(&source), Some(Object::DataSource { .. }))
                    && !connection.output_nearly_full()
                {
                    connection.send_fd(
                        source,
                        1,
                        Arguments::new().string(&mime_type),
                        fd.as_fd(),
                    )?;
                }
            }
            ClipboardEvent::Cancelled { source } => {
                if matches!(objects.get(&source), Some(Object::DataSource { .. })) {
                    connection.send(source, 2, Arguments::new())?;
                }
            }
            ClipboardEvent::DragEnter {
                source,
                surface,
                x,
                y,
            } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                let Some((device, device_version)) =
                    objects.iter().find_map(|(id, object)| match object {
                        Object::DataDevice { version } => Some((*id, *version)),
                        _ => None,
                    })
                else {
                    continue;
                };
                let offer = if let Some(source) = source {
                    while objects.contains_key(&context.next_server_id) {
                        context.next_server_id =
                            context.next_server_id.wrapping_add(1).max(0xff00_0000);
                    }
                    let offer = context.next_server_id;
                    context.next_server_id =
                        context.next_server_id.wrapping_add(1).max(0xff00_0000);
                    connection.register_interface(offer, "wl_data_offer");
                    connection.register_fd_event(offer, 1, 1);
                    objects.insert(
                        offer,
                        Object::DataOffer {
                            version: device_version,
                            source_client: source.client,
                            source: source.source,
                            mime_types: source.mime_types.clone(),
                            drag: true,
                            accepted: None,
                            source_actions: source.actions,
                            target_actions: 0,
                            preferred_action: 0,
                            chosen_action: 0,
                            dropped: false,
                            left: false,
                            finished: false,
                            compositor_text: None,
                            compositor_bytes: None,
                        },
                    );
                    connection.send(device, 0, Arguments::new().new_id(offer))?;
                    for mime_type in source.mime_types {
                        connection.send(offer, 0, Arguments::new().string(&mime_type))?;
                    }
                    if device_version >= 3 {
                        connection.send(offer, 1, Arguments::new().uint(source.actions))?;
                    }
                    offer
                } else {
                    0
                };
                connection.send(
                    device,
                    1,
                    Arguments::new()
                        .uint(next_serial(context))
                        .object(surface)
                        .int(to_fixed(x))
                        .int(to_fixed(y))
                        .object(offer),
                )?;
            }
            ClipboardEvent::DragLeave => {
                for object in objects.values_mut() {
                    if let Object::DataOffer { drag, left, .. } = object
                        && *drag
                    {
                        *left = true;
                    }
                }
                if let Some(device) = objects.iter().find_map(|(id, object)| {
                    matches!(object, Object::DataDevice { .. }).then_some(*id)
                }) {
                    connection.send(device, 2, Arguments::new())?;
                }
            }
            // Sent above.
            ClipboardEvent::DragMotion { .. } => {}
            ClipboardEvent::DragActions => {
                let copy = context
                    .clipboard
                    .locked()
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.copy);
                for (&offer, object) in objects.iter_mut() {
                    if let Object::DataOffer {
                        version,
                        source_client,
                        source,
                        drag,
                        source_actions,
                        target_actions,
                        preferred_action,
                        chosen_action,
                        finished,
                        ..
                    } = object
                        && *drag
                        && !*finished
                        && *version >= 3
                        && *target_actions != 0
                    {
                        let action =
                            dnd_action(*source_actions, *target_actions, *preferred_action, copy);
                        if action != *chosen_action {
                            *chosen_action = action;
                            connection.send(offer, 2, Arguments::new().uint(action))?;
                            context
                                .clipboard
                                .locked()
                                .queues
                                .entry(*source_client)
                                .or_default()
                                .push_back(ClipboardEvent::Action {
                                    source: *source,
                                    action,
                                });
                        }
                    }
                }
            }
            ClipboardEvent::DragDrop => {
                if let Some(device) = objects.iter().find_map(|(id, object)| {
                    matches!(object, Object::DataDevice { .. }).then_some(*id)
                }) {
                    let mut legacy_result = None;
                    let mut rejected_v3 = None;
                    for object in objects.values_mut() {
                        if let Object::DataOffer {
                            version,
                            source_client,
                            source,
                            drag,
                            accepted,
                            chosen_action,
                            dropped,
                            left,
                            finished,
                            ..
                        } = object
                            && *drag
                            && !*left
                            && !*finished
                        {
                            *dropped = true;
                            if *version < 3 {
                                legacy_result = Some((*source_client, *source, accepted.is_some()));
                            } else if accepted.is_none() || *chosen_action == 0 {
                                *left = true;
                                rejected_v3 = Some((*source_client, *source));
                            }
                        }
                    }
                    if let Some((source_client, source)) = rejected_v3 {
                        {
                            let mut clipboard = context.clipboard.locked();
                            clipboard.push(source_client, ClipboardEvent::Cancelled { source });
                            clipboard.drag = None;
                        }
                        context.bell.ring(source_client);
                        connection.send(device, 2, Arguments::new())?;
                        continue;
                    }
                    if let Some((source_client, source, accepted)) = legacy_result {
                        {
                            let mut clipboard = context.clipboard.locked();
                            if !accepted {
                                clipboard.push(source_client, ClipboardEvent::Cancelled { source });
                            } else {
                                clipboard.push(source_client, ClipboardEvent::Finished { source });
                            }
                            clipboard.drag = None;
                        }
                        context.bell.ring(source_client);
                    }
                    connection.send(device, 4, Arguments::new())?;
                }
            }
            ClipboardEvent::Target { source, mime_type } => {
                if matches!(objects.get(&source), Some(Object::DataSource { .. })) {
                    connection.send(
                        source,
                        0,
                        Arguments::new().optional_string(mime_type.as_deref()),
                    )?;
                }
            }
            ClipboardEvent::Action { source, action } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::DataSource { version, .. }) if *version >= 3
                ) {
                    connection.send(source, 5, Arguments::new().uint(action))?;
                }
            }
            ClipboardEvent::DropPerformed { source } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::DataSource { version, .. }) if *version >= 3
                ) {
                    connection.send(source, 3, Arguments::new())?;
                }
            }
            ClipboardEvent::Finished { source } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::DataSource { version, .. }) if *version >= 3
                ) {
                    connection.send(source, 4, Arguments::new())?;
                }
            }
            ClipboardEvent::PrimarySelection(selection) => {
                send_primary_selection_offer(connection, objects, context, selection)?;
            }
            ClipboardEvent::PrimaryCancelled { source } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::PrimarySelectionSource { .. })
                ) {
                    connection.send(source, 1, Arguments::new())?;
                }
            }
            ClipboardEvent::PrimarySend {
                source,
                mime_type,
                fd,
            } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::PrimarySelectionSource { .. })
                ) && !connection.output_nearly_full()
                {
                    connection.send_fd(
                        source,
                        0,
                        Arguments::new().string(&mime_type),
                        fd.as_fd(),
                    )?;
                }
            }
        }
    }
    if !connection.has_queued_output() {
        send_held_drag_motion(connection, objects, context)?;
    }
    Ok(())
}

/// Sends the drag position held back while the client did not read.
fn send_held_drag_motion(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let Some((x, y)) = context.held_input.drag.take() else {
        return Ok(());
    };
    let device = objects
        .iter()
        .find_map(|(id, object)| matches!(object, Object::DataDevice { .. }).then_some(*id));
    if let Some(device) = device {
        connection.send(
            device,
            3,
            Arguments::new()
                .uint(super::now_msec())
                .int(to_fixed(x))
                .int(to_fixed(y)),
        )?;
    }
    Ok(())
}
