//! Crystal's application framework (`plan/framework.md`), shared by
//! the shell, the greeter, the portal, and every Crystal app:
//!
//! - [`App`] trait and multi-surface event-driven [`run`] / [`run_with_options`] loop
//!   over one Wayland [`client`] connection
//! - Retained widget [`tree::Tree`] with stable [`tree::WidgetId`] diffing and damage tracking
//! - Cached two-pass [`layout`] (`Row`, `Column`, `Grid`, `Stack`, `Scroll`, `PanelBox`)
//! - Pointer/keyboard/focus/long-press/double-click [`event`] handling and [`event::Breakpoint`]
//! - Wrapped/clamped/ellipsized [`text`] layout with the spec's type tokens and tabular figures
//! - Adaptive [`theme`] consumer (`crystal_theme_v1`) and glass declarations (`crystal_glass_v1`)
//! - Font Awesome SVG [`icon`] rasterizer with a bounded LRU mask cache, and app logos ([`appicon`])
//! - Deadline-driven [`anim`] engine (`cubic-bezier(0.2, 0.8, 0.2, 1)`)
//! - Accessibility tree export ([`a11y`])
//! - The [`widgets`]: controls, editors, menus, overlays, notifications, settings
//!   rows, tabs, file chooser, pictures, graphs, and QR codes
//! - Desktop services: D-Bus ([`dbus`]), audio ([`pulse`], [`pipewire`], [`sound`]),
//!   printing ([`ipp`]), installed apps and autostart ([`apps`], [`autostart`]),
//!   drag and drop ([`dnd`]), background jobs ([`task`]), GPU surfaces ([`gpu`]),
//!   wallpapers, user directories, and program runners

pub mod a11y;
pub mod anim;
pub mod appicon;
pub mod apps;
pub mod autostart;
pub mod client;
pub mod config;
mod data_send;
pub mod dbus;
pub mod dnd;
pub mod event;
mod event_loop;
pub mod format;
pub mod geom;
pub mod gpu;
pub mod icon;
pub mod ipp;
pub mod layout;
pub mod outputs;
pub mod pipewire;
pub mod pulse;
pub mod runner;
mod scroll_shift;
pub mod sound;
pub mod task;
pub mod text;
pub mod theme;
pub mod thumbs;
pub mod tree;
pub mod userdirs;
pub mod wallpaper;
pub mod widgets;

use anim::{Animator, MotionPolicy};
pub use client::{InputMethodEvent, SurfaceId, SurfaceRoleSpec, SurfaceSpec, WireArg};
use client::{RuntimeEvent, WaylandRuntime};
use crystal_config::ConfigError;
use crystal_renderer::{Canvas, GlassRegion, ScrolledPixels, Tokens};
use crystal_sys::fd::BorrowedFd;
pub use event::Breakpoint;
use event::{InputState, Key, KeyEvent, KeyRepeat, LongPress, Modifiers, PointerButton};
use geom::{DamageList, Point, Scale, Size};
use icon::IconCache;
use layout::{Axis, layout_tree, natural_size, paint_tree};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::marker::PhantomData;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use text::TextEngine;
use theme::{Theme, collect_glass_regions};
use tree::{Node, Tree};

/// Redraw scope requested by [`App::update`], [`App::on_source`], or
/// [`App::on_deadline`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Redraw {
    #[default]
    None,
    /// Repaint the current surface tree without re-running `view()`.
    Paint,
    /// Rebuild `view()` and reconcile against the retained tree.
    View,
}

/// An external file descriptor watched alongside the Wayland socket.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub id: u32,
    pub fd: BorrowedFd<'a>,
    /// Also ready when `fd` can be written.
    pub writable: bool,
}

impl<'a> Source<'a> {
    pub const fn new(id: u32, fd: BorrowedFd<'a>) -> Self {
        Self {
            id,
            fd,
            writable: false,
        }
    }

    /// Also wakes when `fd` can be written. Ask for it only while output is
    /// queued: an idle descriptor is almost always writable.
    pub const fn or_writable(mut self, writable: bool) -> Self {
        self.writable = writable;
        self
    }
}

/// Collection of [`Source`] descriptors returned by [`App::sources`].
/// Allocates zero heap memory when empty.
#[derive(Debug, Default)]
pub struct SourceSet<'a> {
    items: Vec<Source<'a>>,
}

impl<'a> SourceSet<'a> {
    pub const fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn single(source: Source<'a>) -> Self {
        Self {
            items: vec![source],
        }
    }

    pub fn from_slice(sources: &[Source<'a>]) -> Self {
        Self {
            items: sources.to_vec(),
        }
    }

    pub fn push(&mut self, source: Source<'a>) {
        self.items.push(source);
    }
}

impl<'a> Deref for SourceSet<'a> {
    type Target = [Source<'a>];

    fn deref(&self) -> &Self::Target {
        &self.items
    }
}

impl<'a> FromIterator<Source<'a>> for SourceSet<'a> {
    fn from_iter<T: IntoIterator<Item = Source<'a>>>(iter: T) -> Self {
        Self {
            items: iter.into_iter().collect(),
        }
    }
}

/// Read-only context supplied to [`App::view`] / [`App::view_surface`].
pub struct ViewCx<'a, Msg> {
    surface: SurfaceId,
    theme: &'a Theme,
    viewport: Size,
    scale: Scale,
    breakpoint: Breakpoint,
    motion_policy: MotionPolicy,
    _marker: PhantomData<Msg>,
}

impl<Msg> std::fmt::Debug for ViewCx<'_, Msg> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewCx")
            .field("surface", &self.surface)
            .field("viewport", &self.viewport)
            .field("scale", &self.scale)
            .field("breakpoint", &self.breakpoint)
            .field("motion_policy", &self.motion_policy)
            .finish_non_exhaustive()
    }
}

impl<'a, Msg> ViewCx<'a, Msg> {
    pub fn new(
        surface: SurfaceId,
        theme: &'a Theme,
        viewport: Size,
        scale: Scale,
        breakpoint: Breakpoint,
        motion_policy: MotionPolicy,
    ) -> Self {
        Self {
            surface,
            theme,
            viewport,
            scale,
            breakpoint,
            motion_policy,
            _marker: PhantomData,
        }
    }

    pub fn surface(&self) -> SurfaceId {
        self.surface
    }

    pub fn theme(&self) -> &Theme {
        self.theme
    }

    pub fn tokens(&self) -> &Tokens {
        self.theme.tokens()
    }

    pub fn viewport(&self) -> Size {
        self.viewport
    }

    pub fn scale(&self) -> Scale {
        self.scale
    }

    pub fn breakpoint(&self) -> Breakpoint {
        self.breakpoint
    }

    pub fn is_compact(&self) -> bool {
        self.breakpoint.is_compact()
    }

    pub fn motion_policy(&self) -> MotionPolicy {
        self.motion_policy
    }
}

#[derive(Clone, Debug)]
enum SurfaceAction {
    Open(SurfaceId, SurfaceSpec),
    OpenBuffer(SurfaceId, SurfaceSpec),
    Close(SurfaceId),
    Invalidate(SurfaceId, Redraw),
    Commit {
        id: SurfaceId,
        width: u32,
        height: u32,
        argb: bool,
        pixels: Vec<u32>,
    },
    Place(SurfaceId, i32, i32),
    Resize(SurfaceId, u32, u32),
    Opacity(SurfaceId, f32),
    Title(SurfaceId, String),
    Fullscreen(SurfaceId, bool),
    Fit(SurfaceId, Fit),
    ShellRequest(u16, Vec<WireArg>),
    InputMethodGrabKeyboard,
    InputMethodReleaseKeyboard,
    InputMethodCommit {
        serial: u32,
        commit: Option<String>,
        preedit: Option<(String, i32, i32)>,
        delete: Option<(u32, u32)>,
    },
    VirtualKeyboardKeymap(String),
    VirtualKeyboardKey {
        key: u32,
        pressed: bool,
    },
    SetClipboard(String),
    SetClipboardData(Vec<String>, Vec<u8>),
    RequestClipboard,
    CancelClipboard,
    StartDrag {
        surface: SurfaceId,
        paths: Vec<PathBuf>,
        actions: u32,
        label: Option<String>,
    },
    AcceptDrag {
        mime: Option<String>,
        actions: u32,
        preferred: u32,
    },
}

/// Placement of a shell surface whose height follows its content: `x` and
/// `y` in output logical pixels, with `y` its bottom edge when
/// `from_bottom` (panels above the taskbar) and its top edge otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    pub x: i32,
    pub y: i32,
    pub from_bottom: bool,
}

/// Mutable action queue provided to [`App::update`], [`App::on_source`], and
/// [`App::on_deadline`].
pub struct UpdateCx {
    surface: SurfaceId,
    pointer: Option<crate::geom::Point>,
    modifiers: Modifiers,
    breakpoint: Option<Breakpoint>,
    /// During drag and drop: the widgets under the pointer, innermost first.
    drag_path: Vec<tree::WidgetId>,
    quit: bool,
    actions: Vec<SurfaceAction>,
    frame_unseen: bool,
}

impl std::fmt::Debug for UpdateCx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateCx")
            .field("surface", &self.surface)
            .field("pointer", &self.pointer)
            .field("modifiers", &self.modifiers)
            .field("breakpoint", &self.breakpoint)
            .field("quit", &self.quit)
            .field("actions", &self.actions.len())
            .finish_non_exhaustive()
    }
}

impl UpdateCx {
    fn new(surface: SurfaceId) -> Self {
        Self {
            surface,
            pointer: None,
            modifiers: Modifiers::default(),
            breakpoint: None,
            drag_path: Vec::new(),
            quit: false,
            actions: Vec::new(),
            frame_unseen: false,
        }
    }

    /// During drag and drop (`on_drag_enter`, `on_drag_motion`,
    /// `on_drop`): the widgets under the pointer, innermost first. A keyed
    /// node ([`tree::Node::key`]) is found by its key, so a drop target is the
    /// real layout, not an estimate.
    pub fn drag_path(&self) -> &[tree::WidgetId] {
        &self.drag_path
    }

    /// Sets [`Self::drag_path`] (tests).
    pub fn with_drag_path(mut self, path: Vec<tree::WidgetId>) -> Self {
        self.drag_path = path;
        self
    }

    /// Whether the surface's last committed frame has not reached the
    /// screen yet. Crystal completes frames only for shown surfaces, so a
    /// frame still pending at a later deadline means the window is
    /// minimized, on another workspace, or the display is blanked: work
    /// that only feeds the view can sleep until [`App::on_frame_shown`].
    pub fn frame_unseen(&self) -> bool {
        self.frame_unseen
    }

    /// Sets [`Self::frame_unseen`] (tests).
    pub fn with_frame_unseen(mut self, unseen: bool) -> Self {
        self.frame_unseen = unseen;
        self
    }

    pub fn surface(&self) -> SurfaceId {
        self.surface
    }

    /// Last pointer position on the surface that delivered this widget message.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.actions
            .push(SurfaceAction::Title(self.surface, title.into()));
    }

    /// Asks the compositor to show this surface's window fullscreen, or
    /// to stop.
    pub fn set_fullscreen(&mut self, fullscreen: bool) {
        self.actions
            .push(SurfaceAction::Fullscreen(self.surface, fullscreen));
    }

    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    pub fn pointer(&self) -> Option<crate::geom::Point> {
        self.pointer
    }

    /// Layout of the surface that delivered this widget message.
    pub fn breakpoint(&self) -> Option<Breakpoint> {
        self.breakpoint
    }

    /// An action queue outside a run loop, for driving an [`App`] in tests.
    pub fn detached(surface: SurfaceId) -> Self {
        Self::new(surface)
    }

    /// Surfaces the queued actions open (tests).
    pub fn opened(&self) -> Vec<SurfaceId> {
        self.actions
            .iter()
            .filter_map(|action| match action {
                SurfaceAction::Open(id, _) | SurfaceAction::OpenBuffer(id, _) => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// Surfaces the queued actions close (tests).
    pub fn closed(&self) -> Vec<SurfaceId> {
        self.actions
            .iter()
            .filter_map(|action| match action {
                SurfaceAction::Close(id) => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// `crystal_shell_v1` requests queued by the app (tests).
    pub fn shell_requests(&self) -> Vec<(u16, Vec<WireArg>)> {
        self.actions
            .iter()
            .filter_map(|action| match action {
                SurfaceAction::ShellRequest(opcode, args) => Some((*opcode, args.clone())),
                _ => None,
            })
            .collect()
    }

    pub fn open_surface(&mut self, id: SurfaceId, spec: SurfaceSpec) {
        self.actions.push(SurfaceAction::Open(id, spec));
    }

    pub fn close_surface(&mut self, id: SurfaceId) {
        self.actions.push(SurfaceAction::Close(id));
    }

    pub fn invalidate_surface(&mut self, id: SurfaceId, redraw: Redraw) {
        self.actions.push(SurfaceAction::Invalidate(id, redraw));
    }

    /// Opens a surface without a widget tree; fill it with
    /// [`Self::commit_buffer`]. Nothing of it stays resident in the client.
    pub fn open_buffer_surface(&mut self, id: SurfaceId, spec: SurfaceSpec) {
        self.actions.push(SurfaceAction::OpenBuffer(id, spec));
    }

    /// Commits a whole buffer to a surface opened with
    /// [`Self::open_buffer_surface`]. The pixels are freed once sent.
    pub fn commit_buffer(
        &mut self,
        id: SurfaceId,
        width: u32,
        height: u32,
        argb: bool,
        pixels: Vec<u32>,
    ) {
        self.actions.push(SurfaceAction::Commit {
            id,
            width,
            height,
            argb,
            pixels,
        });
    }

    /// Moves a shell surface (`SurfaceRoleSpec::Shell`) on the output.
    pub fn place_surface(&mut self, id: SurfaceId, x: i32, y: i32) {
        self.actions.push(SurfaceAction::Place(id, x, y));
    }

    /// Resizes a surface the client sizes itself (shell and raw surfaces),
    /// in logical pixels.
    pub fn resize_surface(&mut self, id: SurfaceId, width: u32, height: u32) {
        self.actions.push(SurfaceAction::Resize(id, width, height));
    }

    /// Fades a whole surface (popover motion). Changing it repaints nothing;
    /// the retained pixels are re-sent scaled by `opacity`.
    pub fn set_surface_opacity(&mut self, id: SurfaceId, opacity: f32) {
        self.actions.push(SurfaceAction::Opacity(id, opacity));
    }

    /// Makes a shell surface's height follow its content after each layout
    /// and keeps it placed by `fit` (call again to move it, e.g. while a
    /// popover rises).
    pub fn fit_surface(&mut self, id: SurfaceId, fit: Fit) {
        self.actions.push(SurfaceAction::Fit(id, fit));
    }

    /// Sends a raw `crystal_shell_v1` request (trusted shell only).
    pub fn shell_request(&mut self, opcode: u16, args: Vec<WireArg>) {
        self.actions.push(SurfaceAction::ShellRequest(opcode, args));
    }

    /// Grabs the seat's keyboard through `zwp_input_method_v2` (input-method
    /// client only).
    pub fn input_method_grab_keyboard(&mut self) {
        self.actions.push(SurfaceAction::InputMethodGrabKeyboard);
    }

    /// Releases the active `zwp_input_method_keyboard_grab_v2` (input-method
    /// client only).
    pub fn input_method_release_keyboard(&mut self) {
        self.actions.push(SurfaceAction::InputMethodReleaseKeyboard);
    }

    /// Commits pending text changes on `zwp_input_method_v2` (input-method
    /// client only).
    pub fn input_method_commit(
        &mut self,
        serial: u32,
        commit: Option<String>,
        preedit: Option<(String, i32, i32)>,
        delete: Option<(u32, u32)>,
    ) {
        self.actions.push(SurfaceAction::InputMethodCommit {
            serial,
            commit,
            preedit,
            delete,
        });
    }

    /// Uploads the XKB keymap to `zwp_virtual_keyboard_v1` (input-method
    /// client only).
    pub fn virtual_keyboard_keymap(&mut self, keymap: String) {
        self.actions
            .push(SurfaceAction::VirtualKeyboardKeymap(keymap));
    }

    /// Forwards a key press or release through `zwp_virtual_keyboard_v1`
    /// (input-method client only).
    pub fn virtual_keyboard_key(&mut self, key: u32, pressed: bool) {
        self.actions
            .push(SurfaceAction::VirtualKeyboardKey { key, pressed });
    }

    /// Offers UTF-8 `text` as the Wayland clipboard selection.
    pub fn set_clipboard(&mut self, text: impl Into<String>) {
        self.actions.push(SurfaceAction::SetClipboard(text.into()));
    }

    /// Offers `bytes` as the clipboard selection under `mime_types` (a PNG
    /// image as `image/png`).
    pub fn set_clipboard_data(&mut self, mime_types: Vec<String>, bytes: Vec<u8>) {
        self.actions
            .push(SurfaceAction::SetClipboardData(mime_types, bytes));
    }

    /// Requests the current Wayland clipboard text, delivered via [`App::on_clipboard`].
    pub fn request_clipboard(&mut self) {
        self.actions.push(SurfaceAction::RequestClipboard);
    }

    /// Discards a pending paste when its intended editor is replaced.
    pub fn cancel_clipboard(&mut self) {
        self.actions.push(SurfaceAction::CancelClipboard);
    }

    /// Starts a Wayland drag-and-drop operation carrying `paths` as
    /// `text/uri-list` (and plain text fallback).
    pub fn start_file_drag(&mut self, paths: Vec<PathBuf>, actions: u32, label: Option<String>) {
        self.actions.push(SurfaceAction::StartDrag {
            surface: self.surface,
            paths,
            actions,
            label,
        });
    }

    /// Updates MIME acceptance and DnD action negotiation for the active drag
    /// offer over this client.
    pub fn accept_drag(&mut self, mime: Option<String>, actions: u32, preferred: u32) {
        self.actions.push(SurfaceAction::AcceptDrag {
            mime,
            actions,
            preferred,
        });
    }

    /// Drag acceptance responses queued by the app (tests).
    pub fn drag_acceptances(&self) -> Vec<(Option<&str>, u32, u32)> {
        self.actions
            .iter()
            .filter_map(|action| match action {
                SurfaceAction::AcceptDrag {
                    mime,
                    actions,
                    preferred,
                } => Some((mime.as_deref(), *actions, *preferred)),
                _ => None,
            })
            .collect()
    }

    /// Clipboard payloads queued by the app (tests).
    pub fn clipboard_sets(&self) -> Vec<&str> {
        self.actions
            .iter()
            .filter_map(|action| match action {
                SurfaceAction::SetClipboard(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Whether clipboard text was requested (tests).
    pub fn clipboard_requested(&self) -> bool {
        self.actions
            .iter()
            .any(|action| matches!(action, SurfaceAction::RequestClipboard))
    }

    pub fn quit(&mut self) {
        self.quit = true;
    }
}

/// Application trait for Crystal Desktop surfaces (`plan/framework.md`).
pub trait App {
    type Msg: Clone + 'static;

    fn view(&self, cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg>;

    /// Multi-surface override: defaults to [`Self::view`] so single-surface
    /// apps only implement `view`.
    fn view_surface(&self, _surface: SurfaceId, cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg> {
        self.view(cx)
    }

    fn update(&mut self, msg: Self::Msg, cx: &mut UpdateCx) -> Redraw;

    /// Called once after the initial surfaces exist, before the first wait.
    fn init(&mut self, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// Called when `surface` receives a Wayland configure (including initial
    /// configuration and subsequent resizes), with logical `viewport`, `scale`,
    /// and the active `TextEngine` for measuring fonts.
    fn on_configure(
        &mut self,
        _surface: SurfaceId,
        _viewport: Size,
        _scale: Scale,
        _text: &TextEngine,
        _cx: &mut UpdateCx,
    ) -> Redraw {
        Redraw::None
    }

    /// Called after the primary surface receives its effective layout breakpoint.
    fn on_breakpoint(&mut self, _breakpoint: Breakpoint, _cx: &mut UpdateCx) {}

    /// Called when an asynchronous clipboard read completes after
    /// [`UpdateCx::request_clipboard`].
    fn on_clipboard(&mut self, _text: String, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// The session configuration ([`RunOptions::config`]) as first read,
    /// and again whenever it changes, on disk or through a save. The
    /// runner has already applied the shared preferences and the motion
    /// policy to every surface. Called once right after [`Self::init`]. Keep a
    /// clone of `config` to read or save it later; clones share one store.
    fn on_config(&mut self, _config: &config::Settings, _cx: &mut UpdateCx) -> Redraw {
        Redraw::View
    }

    /// The configuration file changed but does not parse or breaks the
    /// schema; the last valid configuration stays in effect.
    fn on_config_error(&mut self, _error: &ConfigError, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// Opts the app into dropped files and folders: the runner accepts
    /// `text/uri-list` drags itself, outlines the primary surface in the
    /// accent colour while one hovers, and passes what is dropped to
    /// [`Self::on_files`]. The `on_drag_*` and [`Self::on_drop`] hooks are
    /// then not called.
    fn accepts_files(&self) -> bool {
        false
    }

    /// Files or folders were dropped on the app (see
    /// [`Self::accepts_files`]); `paths` is never empty.
    fn on_files(&mut self, _paths: Vec<PathBuf>, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// Called when a Wayland drag-and-drop operation enters `surface` at
    /// logical `point`. Call [`UpdateCx::accept_drag`] to accept the offer.
    fn on_drag_enter(
        &mut self,
        _surface: SurfaceId,
        _point: Point,
        _mime_types: &[String],
        _source_actions: u32,
        _cx: &mut UpdateCx,
    ) -> Redraw {
        Redraw::None
    }

    /// Called when the pointer moves over `surface` during a Wayland drag.
    fn on_drag_motion(&mut self, _surface: SurfaceId, _point: Point, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// Called when a Wayland drag leaves `surface` or is rejected on drop.
    fn on_drag_leave(&mut self, _surface: SurfaceId, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// Called when a file/folder drop (`text/uri-list`) finishes transferring
    /// onto `surface` at logical `point` with the negotiated DnD `action`.
    fn on_drop(
        &mut self,
        _surface: SurfaceId,
        _point: Point,
        _action: u32,
        _paths: Vec<PathBuf>,
        _cx: &mut UpdateCx,
    ) -> Redraw {
        Redraw::None
    }

    /// Called when a drag started by this app finishes or is cancelled.
    fn on_drag_finished(&mut self, _cancelled: bool, _action: u32, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// A button press on a surface opened with
    /// [`UpdateCx::open_buffer_surface`] (it has no widget tree), at
    /// surface-local logical `(x, y)`.
    fn on_buffer_press(
        &mut self,
        _surface: SurfaceId,
        _button: PointerButton,
        _x: f32,
        _y: f32,
        _cx: &mut UpdateCx,
    ) -> Redraw {
        Redraw::None
    }

    /// Opts a raw buffer surface into the framework's long-press gesture.
    fn buffer_has_long_press(&self, _surface: SurfaceId) -> bool {
        false
    }

    fn on_buffer_long_press(
        &mut self,
        _surface: SurfaceId,
        _point: Point,
        _cx: &mut UpdateCx,
    ) -> Redraw {
        Redraw::None
    }

    /// The displays changed: one came, went, moved, or changed mode or
    /// scale. The primary is first.
    fn on_outputs(&mut self, _outputs: &[outputs::OutputInfo], _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// A raw `crystal_shell_v1` event (trusted shell only).
    fn on_protocol(&mut self, _opcode: u16, _body: &[u8], _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// A `zwp_input_method_v2`, keyboard-grab, or `zwp_input_popup_surface_v2`
    /// event (input-method client only).
    fn on_input_method(&mut self, _event: InputMethodEvent, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// A key press or release on `surface`, offered before widget keyboard
    /// handling (Tab focus, Enter/Space activation). Return `Some` to
    /// consume it.
    fn on_key(
        &mut self,
        _surface: SurfaceId,
        _key: &KeyEvent,
        _cx: &mut UpdateCx,
    ) -> Option<Redraw> {
        None
    }

    fn on_keyboard_focus(&mut self, _focused: bool, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// A text entry the app keeps itself (not a [`widgets::TextArea`],
    /// which takes part on its own) that has the keyboard on `surface`.
    /// While one is reported, composed input (CJK) and the emoji picker
    /// type into it through [`Self::on_key`]: characters arrive in
    /// [`KeyEvent::text`], deletions as Backspace and Delete.
    fn text_entry(&self, _surface: SurfaceId) -> Option<TextEntry> {
        None
    }

    /// Text the input method is composing for the app's own entry, with
    /// its cursor (a byte offset), shown at the entry's caret until it is
    /// committed or cleared (`None`).
    fn on_preedit(
        &mut self,
        _surface: SurfaceId,
        _preedit: Option<(String, Option<usize>)>,
        _cx: &mut UpdateCx,
    ) -> Redraw {
        Redraw::None
    }

    /// A committed frame of `surface` reached the screen.
    fn on_frame_shown(&mut self, _surface: SurfaceId, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    fn sources(&self) -> SourceSet<'_> {
        SourceSet::new()
    }

    fn on_source(&mut self, _source_id: u32, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    fn next_deadline(&self) -> Option<Instant> {
        None
    }

    fn on_deadline(&mut self, _now: Instant, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    /// The desktop's adaptive theme changed (a new wallpaper, accent, or
    /// glass setting). Surfaces repaint by themselves; this is for apps
    /// that pass the look on, such as the shell's theme export.
    fn on_theme(&mut self, _tokens: &Tokens, _cx: &mut UpdateCx) {}

    fn on_surface_close(&mut self, surface: SurfaceId, cx: &mut UpdateCx) {
        if surface == SurfaceId::PRIMARY {
            cx.quit();
        } else {
            cx.close_surface(surface);
        }
    }
}

/// Rendered frame output produced by [`SurfaceState::render`].
#[derive(Clone, Debug)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub damage: Vec<crystal_renderer::Rect>,
    pub glass_regions_changed: bool,
    /// Set if the frame is the last one moved; `damage` still covers it all.
    pub scrolled: Option<ScrolledPixels>,
}

/// Retained state for a single surface (tree, theme, input, animations, pixel
/// buffer, damage list, and glass regions).
pub struct SurfaceState<Msg> {
    pub id: SurfaceId,
    pub tree: Tree<Msg>,
    pub theme: Theme,
    pub input: InputState,
    pub animator: Animator,
    pub motion_policy: MotionPolicy,
    pub viewport_px: (u32, u32),
    pub logical_size: (u32, u32),
    pub scale: Scale,
    output_breakpoint: Option<Breakpoint>,
    pub argb: bool,
    pub clear_color: Option<u32>,
    pub configured: bool,
    pub view_dirty: bool,
    pub frame_pending: bool,
    /// When the next frame may be drawn ([`anim::frame_interval`] after the
    /// last one).
    next_frame: Option<Instant>,
    /// Whole-surface opacity applied when pixels are sent (popover fades).
    pub opacity: f32,
    /// Content-fitted placement (see [`UpdateCx::fit_surface`]).
    pub fit: Option<Fit>,
    fit_dirty: bool,
    placed: Option<(i32, i32)>,
    pixels: Vec<u32>,
    direct_shm: bool,
    damage: DamageList,
    last_glass_regions: Vec<GlassRegion>,
    /// While an accessibility consumer subscribes: the tree revision last
    /// reported with `changed`. `None` (the norm) costs nothing per frame.
    a11y_reported: Option<u64>,
    /// `set_private` was sent for this surface.
    a11y_private_sent: bool,
}

impl<Msg> std::fmt::Debug for SurfaceState<Msg> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SurfaceState")
            .field("id", &self.id)
            .field("viewport_px", &self.viewport_px)
            .field("logical_size", &self.logical_size)
            .field("scale", &self.scale)
            .field("configured", &self.configured)
            .field("view_dirty", &self.view_dirty)
            .field("frame_pending", &self.frame_pending)
            .finish_non_exhaustive()
    }
}

impl<Msg> SurfaceState<Msg> {
    pub fn new(id: SurfaceId, width: u32, height: u32, scale: Scale, argb: bool) -> Self {
        Self::new_surface(id, width, height, scale, argb, false)
    }

    fn new_surface(
        id: SurfaceId,
        width: u32,
        height: u32,
        scale: Scale,
        argb: bool,
        direct_shm: bool,
    ) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            id,
            tree: Tree::new(),
            theme: Theme::default(),
            input: InputState::new(),
            animator: Animator::new(),
            motion_policy: MotionPolicy::default(),
            viewport_px: (w, h),
            logical_size: (
                scale.to_logical_f32(w as f32).round().max(1.0) as u32,
                scale.to_logical_f32(h as f32).round().max(1.0) as u32,
            ),
            scale,
            output_breakpoint: None,
            argb,
            clear_color: None,
            configured: false,
            view_dirty: true,
            frame_pending: false,
            next_frame: None,
            opacity: 1.0,
            fit: None,
            fit_dirty: false,
            placed: None,
            pixels: if direct_shm {
                Vec::new()
            } else {
                vec![0; w as usize * h as usize]
            },
            direct_shm,
            damage: DamageList::new(),
            last_glass_regions: Vec::new(),
            a11y_reported: None,
            a11y_private_sent: false,
        }
    }

    pub fn viewport_logical(&self) -> Size {
        Size::new(
            self.scale.to_logical_f32(self.viewport_px.0 as f32),
            self.scale.to_logical_f32(self.viewport_px.1 as f32),
        )
    }

    pub fn breakpoint(&self) -> Breakpoint {
        if self.output_breakpoint == Some(Breakpoint::Compact) {
            Breakpoint::Compact
        } else {
            Breakpoint::from_logical_width(self.viewport_logical().width)
        }
    }

    pub fn set_output_breakpoint(&mut self, breakpoint: Option<Breakpoint>) -> bool {
        let prev = self.breakpoint();
        if self.output_breakpoint != breakpoint {
            self.output_breakpoint = breakpoint;
            if self.breakpoint() != prev {
                self.view_dirty = true;
                return true;
            }
        }
        false
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn glass_regions(&self) -> &[GlassRegion] {
        &self.last_glass_regions
    }

    pub fn configure(&mut self, width: u32, height: u32, scale: Scale) {
        let w = width.max(1);
        let h = height.max(1);
        let size_changed = self.viewport_px != (w, h) || self.scale != scale || !self.configured;
        self.viewport_px = (w, h);
        self.scale = scale;
        self.configured = true;
        let needed = w as usize * h as usize;
        if !self.direct_shm && self.pixels.len() != needed {
            self.pixels.resize(needed, self.background_pixel());
        }
        if size_changed {
            self.tree.mark_all_layout_dirty();
            self.damage.push(crystal_renderer::Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            });
            self.view_dirty = true;
        }
    }

    /// Sets the whole-surface opacity; a change re-sends every pixel.
    pub fn set_opacity(&mut self, opacity: f32) {
        let opacity = opacity.clamp(0.0, 1.0);
        if (opacity - self.opacity).abs() > f32::EPSILON {
            self.opacity = opacity;
            self.damage.push(self.full_rect_px());
        }
    }

    pub fn apply_tokens(&mut self, tokens: Tokens) -> bool {
        if self.theme.apply_tokens(tokens) {
            self.tree.mark_all_paint_dirty();
            self.damage.push(self.full_rect_px());
            self.view_dirty = true;
            true
        } else {
            false
        }
    }

    pub fn reconcile(&mut self, root: Node<Msg>)
    where
        Msg: Clone,
    {
        self.tree.reconcile(root);
        self.input.sync_after_reconcile(&mut self.tree);
        self.view_dirty = false;
    }

    /// When this surface may draw again, if that is still ahead.
    fn frame_wait(&self, now: Instant) -> Option<Instant> {
        self.next_frame.filter(|&at| at > now)
    }

    pub fn has_pending_work(&self) -> bool {
        self.view_dirty
            || self.tree.has_layout_dirty()
            || self.tree.has_paint_dirty()
            || !self.damage.is_empty()
    }

    fn full_rect_px(&self) -> crystal_renderer::Rect {
        crystal_renderer::Rect {
            x: 0,
            y: 0,
            width: self.viewport_px.0,
            height: self.viewport_px.1,
        }
    }

    fn background_pixel(&self) -> u32 {
        match self.clear_color {
            Some(c) => c,
            None if self.argb => 0,
            None => self.theme.tokens().window,
        }
    }

    /// Runs layout on dirty subtrees, paints ONLY damaged rectangles into the
    /// retained pixel buffer using `Canvas::set_clip`, and extracts updated
    /// glass regions.
    pub fn render(
        &mut self,
        text: &mut TextEngine,
        icons: &mut IconCache,
        now: Instant,
    ) -> RenderedFrame
    where
        Msg: Clone,
    {
        let mut pixels = std::mem::take(&mut self.pixels);
        let frame = self.render_into(text, icons, now, &mut pixels, DamageList::new(), false);
        self.pixels = pixels;
        frame
    }

    fn render_into(
        &mut self,
        text: &mut TextEngine,
        icons: &mut IconCache,
        now: Instant,
        pixels: &mut [u32],
        stale: DamageList,
        zeroed: bool,
    ) -> RenderedFrame
    where
        Msg: Clone,
    {
        let viewport = self.viewport_logical();
        let bp = self.breakpoint();
        self.tree.arm_pending_scrollbars(now, self.motion_policy);
        if self.tree.has_layout_dirty() {
            layout_tree(&mut self.tree, viewport, self.scale, bp, text, &self.theme);
            if self.tree.scrolled() {
                self.input.sync_after_scroll(&mut self.tree);
            }
        }

        let bounds = self.full_rect_px();
        let undamaged = self.damage.is_empty();
        let scroll = self.tree.take_scroll();
        for logical_dmg in self.tree.take_damage() {
            self.damage.push(self.scale.to_physical_rect(logical_dmg));
        }
        self.damage.clip_to(bounds);

        let bg = self.background_pixel();
        let damage_rects = self.damage.as_slice().to_vec();
        // The pixels can move if they are the last frame's.
        let shift = scroll
            .filter(|_| undamaged && stale.is_empty() && !zeroed && self.opacity >= 1.0)
            .and_then(|scroll| {
                scroll_shift::plan(&self.tree, scroll, &self.theme, self.scale, bounds)
            });
        self.damage.extend(stale.as_slice().iter().copied());
        self.damage.clip_to(bounds);
        if !self.damage.as_slice().is_empty() {
            let (w, h) = self.viewport_px;
            text.set_contrast_backdrop(self.theme.tokens().window);
            // A new buffer is already transparent: clearing it would only
            // make its untouched pages resident.
            let clear = !(zeroed && bg == 0);
            if let Some(shift) = &shift {
                shift.move_in(pixels, w as usize);
            }
            let drawn = shift
                .as_ref()
                .map_or(self.damage.as_slice(), |shift| &shift.changed);
            for &dmg in drawn {
                let mut paint = |canvas: &mut Canvas<'_>| {
                    paint_tree(
                        &mut self.tree,
                        canvas,
                        dmg,
                        &self.theme,
                        text,
                        icons,
                        self.scale,
                        bp,
                        now,
                    );
                };
                if !clear || (self.direct_shm && bg == 0 && release_clear(pixels, w, dmg)) {
                    paint(&mut Canvas::new(pixels, w, h));
                } else {
                    Canvas::draw_over(pixels, (w, h), dmg, bg, paint);
                }
            }
            if self.direct_shm && self.opacity < 1.0 {
                let alpha = (self.opacity * 255.0).round() as u32;
                for rect in self.damage.as_slice() {
                    for y in rect.y as usize..rect.y as usize + rect.height as usize {
                        let start = y * w as usize + rect.x as usize;
                        for pixel in &mut pixels[start..start + rect.width as usize] {
                            *pixel = client::scale_premultiplied(*pixel, alpha);
                        }
                    }
                }
            }
            self.tree.clear_paint_flags();
            self.damage.clear();
        }

        let regions = collect_glass_regions(&self.tree, self.scale, bounds);
        let glass_regions_changed = regions != self.last_glass_regions;
        if glass_regions_changed {
            self.last_glass_regions = regions;
        }

        RenderedFrame {
            width: self.viewport_px.0,
            height: self.viewport_px.1,
            damage: damage_rects,
            glass_regions_changed,
            scrolled: shift,
        }
    }
}

/// Clearing a transparent shared buffer releases its pages from this many
/// contiguous bytes on, instead of writing zeros.
const RELEASE_CLEAR_BYTES: usize = 64 << 10;

/// Clears `rect` (inside the buffer) by giving its pages back, if it is a
/// large area with little drawn in it: a desktop-sized, mostly empty surface
/// then holds memory only where something is drawn. Returns whether it did.
fn release_clear(pixels: &mut [u32], stride: u32, rect: crystal_renderer::Rect) -> bool {
    // Only full-width rows are one contiguous span.
    if rect.x != 0
        || rect.width != stride
        || rect.width as usize * rect.height as usize * 4 < RELEASE_CLEAR_BYTES
    {
        return false;
    }
    let start = rect.y as usize * stride as usize;
    let area = &mut pixels[start..start + rect.width as usize * rect.height as usize];
    if mostly_drawn(area) {
        return false;
    }
    crystal_sys::shm::zero_pixels(area);
    true
}

/// Whether most of `area` held something last frame, judged by a few evenly
/// spread pixels. Such an area is about to be drawn again, so its pages are
/// written, not released: faulting every page of a window back in costs
/// more than drawing it.
fn mostly_drawn(area: &[u32]) -> bool {
    const SAMPLES: usize = 64;
    // An odd step does not line up with rows or pages.
    let step = (area.len() / SAMPLES).max(1) | 1;
    let (drawn, seen) = area
        .iter()
        .step_by(step)
        .fold((0, 0), |(drawn, seen), &pixel| {
            (drawn + usize::from(pixel != 0), seen + 1)
        });
    drawn * 2 > seen
}

#[cfg(test)]
mod clear_tests {
    use super::{mostly_drawn, release_clear};

    #[test]
    fn a_clear_tells_a_drawn_window_from_a_nearly_empty_layer() {
        let (width, height) = (400u32, 300u32);
        let row = width as usize;
        let mut pixels = vec![0u32; row * height as usize];
        assert!(!mostly_drawn(&pixels));
        // A few icons along one edge.
        for y in 0..height as usize {
            pixels[y * row..y * row + 60].fill(0xffff_ffff);
        }
        assert!(!mostly_drawn(&pixels));
        pixels.fill(0x8020_2020);
        assert!(mostly_drawn(&pixels));
        let all = crystal_renderer::Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        assert!(!release_clear(&mut pixels, width, all));
        pixels[row..].fill(0);
        assert!(release_clear(&mut pixels, width, all));
        assert!(pixels.iter().all(|&pixel| pixel == 0));
        // Rows that are not contiguous have no pages of their own.
        let part = crystal_renderer::Rect { x: 1, ..all };
        assert!(!release_clear(&mut pixels, width, part));
    }
}

/// Deterministic headless surface host for widget unit/golden tests.
pub struct HeadlessSurface<Msg> {
    pub surface: SurfaceState<Msg>,
    pub text: TextEngine,
    pub icons: IconCache,
    pub now: Instant,
}

impl<Msg> std::fmt::Debug for HeadlessSurface<Msg> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessSurface")
            .field("surface", &self.surface)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

impl<Msg: Clone + 'static> HeadlessSurface<Msg> {
    pub fn new(
        width_logical: u32,
        height_logical: u32,
        scale: Scale,
        font: crystal_renderer::SoftwareFont,
    ) -> Self {
        let phys_w = scale.to_physical_u32(width_logical as f32).max(1);
        let phys_h = scale.to_physical_u32(height_logical as f32).max(1);
        let mut surface = SurfaceState::new(SurfaceId::PRIMARY, phys_w, phys_h, scale, true);
        surface.configure(phys_w, phys_h, scale);
        Self {
            surface,
            text: TextEngine::from_font(font),
            icons: IconCache::new(),
            now: Instant::now(),
        }
    }

    pub fn set_tokens(&mut self, tokens: Tokens) {
        self.surface.apply_tokens(tokens);
    }

    /// Sets the surface's accessibility text scale (`0.75..=2.0`).
    pub fn set_text_scale(&mut self, scale: f32) {
        let clamped = scale.clamp(0.75, 2.0);
        if self.surface.theme.set_text_scale(clamped) {
            self.surface.tree.mark_all_layout_dirty();
        }
    }

    pub fn set_clear_color(&mut self, color: Option<u32>) {
        self.surface.clear_color = color;
        self.surface.damage.push(self.surface.full_rect_px());
    }

    pub fn render_node(&mut self, node: Node<Msg>) -> RenderedFrame {
        let scale = self.surface.theme.text_scale();
        crate::text::with_text_scale(scale, || {
            self.surface.reconcile(node);
            self.surface
                .render(&mut self.text, &mut self.icons, self.now)
        })
    }

    pub fn view_cx(&self, surface: SurfaceId) -> ViewCx<'_, Msg> {
        ViewCx::new(
            surface,
            &self.surface.theme,
            self.surface.viewport_logical(),
            self.surface.scale,
            self.surface.breakpoint(),
            self.surface.motion_policy,
        )
    }

    pub fn render_app<A: App<Msg = Msg>>(&mut self, app: &A) -> RenderedFrame {
        let scale = self.surface.theme.text_scale();
        crate::text::with_text_scale(scale, || {
            let mut cx = self.view_cx(self.surface.id);
            let node = app.view_surface(self.surface.id, &mut cx);
            self.surface.reconcile(node);
            self.surface
                .render(&mut self.text, &mut self.icons, self.now)
        })
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> Vec<Msg> {
        self.surface
            .input
            .pointer_motion(&mut self.surface.tree, Point::new(x, y))
    }

    pub fn pointer_button(&mut self, button: PointerButton, pressed: bool) -> Vec<Msg> {
        self.surface
            .input
            .pointer_button(&mut self.surface.tree, button, pressed, self.now)
    }

    pub fn pointer_leave(&mut self) -> Vec<Msg> {
        self.surface.input.pointer_leave(&mut self.surface.tree)
    }

    pub fn scroll(&mut self, axis: Axis, delta: f32) -> bool {
        self.surface.input.pointer_axis(
            &mut self.surface.tree,
            axis,
            delta,
            self.now,
            self.surface.motion_policy,
        )
    }

    pub fn key(&mut self, key: Key, pressed: bool) -> Vec<Msg> {
        self.surface.input.key(&mut self.surface.tree, key, pressed)
    }

    pub fn advance(&mut self, dt: Duration) -> Vec<Msg> {
        self.now += dt;
        let msgs = self
            .surface
            .input
            .check_deadlines(&mut self.surface.tree, self.now);
        self.surface
            .tree
            .tick_scrollbars(self.now, self.surface.motion_policy);
        let animated = self.surface.animator.tick(self.now);
        for id in animated {
            if let Some(idx) = self.surface.tree.index_of(id) {
                self.surface.tree.mark_paint_dirty(idx);
            }
        }
        msgs
    }

    pub fn render_dirty(&mut self) -> RenderedFrame {
        let scale = self.surface.theme.text_scale();
        crate::text::with_text_scale(scale, || {
            self.surface
                .render(&mut self.text, &mut self.icons, self.now)
        })
    }

    pub fn size_px(&self) -> (u32, u32) {
        self.surface.viewport_px
    }

    pub fn pixels(&self) -> &[u32] {
        self.surface.pixels()
    }
}

/// Counters updated by the [`run_with_options`] event loop for idle and frame
/// verification tests.
#[derive(Debug, Default)]
pub struct RunStats {
    pub poll_wakeups: AtomicU64,
    pub frames_committed: AtomicU64,
    /// Accessibility snapshots built (only on a compositor request).
    pub a11y_snapshots: AtomicU64,
    /// `changed` notifications sent to the compositor.
    pub a11y_changes: AtomicU64,
}

impl RunStats {
    pub fn poll_wakeups(&self) -> u64 {
        self.poll_wakeups.load(Ordering::Relaxed)
    }

    pub fn frames_committed(&self) -> u64 {
        self.frames_committed.load(Ordering::Relaxed)
    }

    pub fn a11y_snapshots(&self) -> u64 {
        self.a11y_snapshots.load(Ordering::Relaxed)
    }

    pub fn a11y_changes(&self) -> u64 {
        self.a11y_changes.load(Ordering::Relaxed)
    }
}

/// Optional configuration for [`run_with_options`].
#[derive(Clone, Default)]
pub struct RunOptions {
    pub wayland_socket: Option<PathBuf>,
    pub extra_surfaces: Vec<(SurfaceId, SurfaceSpec)>,
    pub scale: Scale,
    pub font_override: Option<Arc<[u8]>>,
    /// Skip the companion monospace face in an app that uses only UI text.
    pub ui_font_only: bool,
    pub stats: Option<Arc<RunStats>>,
    /// An already-connected compositor socket (the trusted shell's inherited
    /// descriptor) used instead of `WAYLAND_DISPLAY`.
    pub stream: Option<Arc<crystal_sys::net::UnixStream>>,
    /// The session configuration the app follows (see
    /// [`App::on_config`]). Without it only the session's
    /// [`config::animations_disabled`] shapes the motion policy.
    pub config: Option<config::Settings>,
    /// The largest text scale given surfaces take from Refract ›
    /// Accessibility › Text size: fixed-height chrome such as the taskbar,
    /// which the magnifier and display scale enlarge instead.
    pub text_scale_limits: &'static [(SurfaceId, f32)],
}

impl std::fmt::Debug for RunOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunOptions")
            .field("wayland_socket", &self.wayland_socket)
            .field("extra_surfaces", &self.extra_surfaces)
            .field("scale", &self.scale)
            .field(
                "font_override_bytes",
                &self.font_override.as_ref().map(|bytes| bytes.len()),
            )
            .field("ui_font_only", &self.ui_font_only)
            .field("stats", &self.stats)
            .field("has_stream", &self.stream.is_some())
            .field("config", &self.config.is_some())
            .field("text_scale_limits", &self.text_scale_limits)
            .finish()
    }
}

/// Runs `app` with a primary surface over the ambient Wayland display.
pub fn run<A: App>(primary: SurfaceSpec, app: A) -> io::Result<()> {
    run_with_options(primary, RunOptions::default(), app)
}

/// Runs `app` with explicit [`RunOptions`] (custom Wayland socket path for
/// tests, extra initial surfaces, or [`RunStats`] telemetry).
pub fn run_with_options<A: App>(
    primary: SurfaceSpec,
    options: RunOptions,
    app: A,
) -> io::Result<()> {
    event_loop::Runner::new(Some(primary), options, app)?.run()
}

/// Runs `app` with no initial surfaces, opening and closing surfaces on
/// demand through [`UpdateCx::open_surface`] and [`UpdateCx::close_surface`].
pub fn run_without_surface<A: App>(options: RunOptions, app: A) -> io::Result<()> {
    event_loop::Runner::new(None, options, app)?.run()
}

/// An app-kept text entry with the keyboard ([`App::text_entry`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextEntry {
    /// The text around the caret, with the caret and anchor as byte
    /// offsets (`None`: not shared, for example a password).
    pub surrounding: Option<(String, u32, u32)>,
    /// A password: the input method stays out of it.
    pub masked: bool,
    pub multiline: bool,
    /// A terminal (the input method's content purpose).
    pub terminal: bool,
    /// The caret in the surface's logical coordinates, where candidates
    /// open.
    pub caret: Option<geom::Rect>,
}
