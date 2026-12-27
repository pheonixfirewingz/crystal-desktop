//! Crystal's application framework (`plan/crystal_ui_framework.md`), shared by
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
pub mod format;
pub mod geom;
pub mod gpu;
pub mod icon;
pub mod ipp;
pub mod layout;
pub mod pipewire;
pub mod pulse;
pub mod runner;
pub mod sound;
pub mod task;
pub mod text;
pub mod theme;
pub mod tree;
pub mod userdirs;
pub mod wallpaper;
pub mod widgets;

use anim::{Animator, MotionPolicy};
use client::{RuntimeEvent, WaylandRuntime};
pub use client::{SurfaceId, SurfaceRoleSpec, SurfaceSpec, WireArg};
use crystal_config::ConfigError;
use crystal_renderer::{Canvas, GlassRegion, Tokens};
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
            quit: false,
            actions: Vec::new(),
            frame_unseen: false,
        }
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

/// Application trait for Crystal Desktop surfaces (`plan/crystal_ui_framework.md`).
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

    /// A raw `crystal_shell_v1` event (trusted shell only).
    fn on_protocol(&mut self, _opcode: u16, _body: &[u8], _cx: &mut UpdateCx) -> Redraw {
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
        }

        let bounds = self.full_rect_px();
        for logical_dmg in self.tree.take_damage() {
            self.damage.push(self.scale.to_physical_rect(logical_dmg));
        }
        self.damage.clip_to(bounds);

        let bg = self.background_pixel();
        let damage_rects = self.damage.as_slice().to_vec();
        self.damage.extend(stale.as_slice().iter().copied());
        self.damage.clip_to(bounds);
        if !self.damage.as_slice().is_empty() {
            let (w, h) = self.viewport_px;
            text.set_contrast_backdrop(self.theme.tokens().window);
            // A new buffer is already transparent: clearing it would only
            // make its untouched pages resident.
            let clear = !(zeroed && bg == 0);
            for &dmg in self.damage.as_slice() {
                if clear {
                    clear_rect(pixels, w, dmg, bg, self.direct_shm);
                }
                let mut canvas = Canvas::new(pixels, w, h);
                paint_tree(
                    &mut self.tree,
                    &mut canvas,
                    dmg,
                    &self.theme,
                    text,
                    icons,
                    self.scale,
                    bp,
                    now,
                );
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
        }
    }
}

/// Clearing a transparent shared buffer releases its pages from this many
/// contiguous bytes on, instead of writing zeros.
const RELEASE_CLEAR_BYTES: usize = 64 << 10;

fn clear_rect(
    pixels: &mut [u32],
    stride: u32,
    rect: crystal_renderer::Rect,
    fill: u32,
    shared: bool,
) {
    let x0 = rect.x.max(0) as usize;
    let y0 = rect.y.max(0) as usize;
    let x1 = (x0 + rect.width as usize).min(stride as usize);
    let max_rows = pixels.len() / stride.max(1) as usize;
    let y1 = (y0 + rect.height as usize).min(max_rows);
    // Full-width rows are one contiguous span: a large transparent one
    // gives its pages back (a desktop-sized, mostly empty surface then
    // holds memory only where something is drawn).
    if shared
        && fill == 0
        && x0 == 0
        && x1 == stride as usize
        && (y1.saturating_sub(y0)) * stride as usize * 4 >= RELEASE_CLEAR_BYTES
    {
        crystal_sys::shm::zero_pixels(&mut pixels[y0 * x1..y1 * x1]);
        return;
    }
    for row in y0..y1 {
        let start = row * stride as usize + x0;
        let end = row * stride as usize + x1;
        pixels[start..end].fill(fill);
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

    pub fn set_clear_color(&mut self, color: Option<u32>) {
        self.surface.clear_color = color;
        self.surface.damage.push(self.surface.full_rect_px());
    }

    pub fn render_node(&mut self, node: Node<Msg>) -> RenderedFrame {
        self.surface.reconcile(node);
        self.surface
            .render(&mut self.text, &mut self.icons, self.now)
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
        let mut cx = self.view_cx(self.surface.id);
        let node = app.view_surface(self.surface.id, &mut cx);
        self.render_node(node)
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
        self.surface
            .render(&mut self.text, &mut self.icons, self.now)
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
    mut options: RunOptions,
    mut app: A,
) -> io::Result<()> {
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    if options.stats.is_none() {
        let _ = crystal_sys::process::prefer_efficiency_cores();
    }
    let mut settings = options.config.take();
    let mut config_watch = settings
        .as_ref()
        .and_then(|settings| crystal_config::ConfigWatcher::new(&settings.path()).ok());
    let mut look = Look::of(settings.as_ref().map(config::Settings::current));
    look.apply_globals();
    let mut file_hover = false;
    let mut runtime = match (options.stream.take(), &options.wayland_socket) {
        (Some(stream), _) => WaylandRuntime::connect_stream(stream.try_clone()?)?,
        (None, Some(path)) => WaylandRuntime::connect_to_path(path)?,
        (None, None) => WaylandRuntime::connect_default()?,
    };
    let mut text = match &options.font_override {
        Some(bytes) => {
            TextEngine::from_font(crystal_renderer::SoftwareFont::from_bytes(bytes.clone())?)
        }
        None if options.ui_font_only => {
            TextEngine::from_font(crystal_renderer::SoftwareFont::open_default_ui()?)
        }
        None => TextEngine::open_default()?,
    };
    let mut icons = IconCache::new();
    let initial_tokens = runtime.tokens();
    let initial_breakpoint = runtime.compact().map(breakpoint_from_compact);

    let mut active_scale = options.scale;
    let mut surfaces: BTreeMap<SurfaceId, SurfaceState<A::Msg>> = BTreeMap::new();
    let mut init_list = vec![(SurfaceId::PRIMARY, primary)];
    init_list.extend(options.extra_surfaces);
    for (id, spec) in init_list {
        runtime.create_surface(id, &spec)?;
        runtime.set_surface_logical_size(id, spec.initial_size.0, spec.initial_size.1);
        let phys_w = active_scale
            .to_physical_u32(spec.initial_size.0 as f32)
            .max(1);
        let phys_h = active_scale
            .to_physical_u32(spec.initial_size.1 as f32)
            .max(1);
        // Every runtime surface paints straight into its released SHM buffer:
        // no retained heap copy, and one buffer where the compositor copies
        // on commit (see `WaylandRuntime::paint_shm`).
        let mut st = SurfaceState::new_surface(id, phys_w, phys_h, active_scale, spec.argb, true);
        st.logical_size = (spec.initial_size.0.max(1), spec.initial_size.1.max(1));
        st.apply_tokens(initial_tokens);
        look.apply(&mut st);
        st.set_output_breakpoint(initial_breakpoint);
        if matches!(
            spec.role,
            SurfaceRoleSpec::Raw | SurfaceRoleSpec::Shell { .. }
        ) {
            st.configure(phys_w, phys_h, active_scale);
        }
        surfaces.insert(id, st);
    }

    let mut running = true;
    let mut last_wait = client::WaitResult::default();
    let mut extra_source_ids: Vec<u32> = Vec::new();
    let mut buffer_surfaces: BTreeSet<SurfaceId> = BTreeSet::new();
    let mut buffer_pointer = Point::ZERO;
    let mut buffer_long_press: Option<(SurfaceId, LongPress)> = None;
    let mut modifiers = Modifiers::default();
    let mut raw_modifiers = (0u32, 0u32, 0u32, 0u32);
    let mut keymap: Option<event::XkbInput> = None;
    let mut key_repeat = KeyRepeat::<SurfaceId>::new();
    let mut text_input_key: Option<(widgets::FieldInput, SurfaceId)> = None;
    let mut text_input_wanted: Option<client::TextInputState> = None;
    {
        let mut pending_actions = Vec::new();
        let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
        let redraw = app.init(&mut cx);
        apply_update_cx(cx, &mut pending_actions, &mut running);
        mark_all(&mut surfaces, redraw);
        if let Some(settings) = &mut settings {
            settings.take_change();
            let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
            let redraw = app.on_config(settings, &mut cx);
            apply_update_cx(cx, &mut pending_actions, &mut running);
            mark_all(&mut surfaces, redraw);
        }
        process_surface_actions(
            &mut runtime,
            &mut surfaces,
            &mut buffer_surfaces,
            &mut pending_actions,
            active_scale,
            &mut text,
            look,
        )?;
    }

    while running {
        let mut app_redraw = Redraw::None;
        let mut pending_actions: Vec<SurfaceAction> = Vec::new();

        // 1. Drain all buffered Wayland events.
        loop {
            let ev = match runtime.poll_event() {
                Ok(Some(ev)) => ev,
                Ok(None) => break,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    running = false;
                    break;
                }
                Err(err) => return Err(err),
            };

            match ev {
                // Widget surfaces draw on the CPU into SHM; only apps
                // driving a `gpu::GpuSurface` share GPU buffers.
                RuntimeEvent::BufferReleased { .. } => {}
                RuntimeEvent::Configure {
                    surface,
                    width,
                    height,
                } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        st.logical_size = (width.max(1), height.max(1));
                        let phys_w = st.scale.to_physical_u32(width as f32).max(1);
                        let phys_h = st.scale.to_physical_u32(height as f32).max(1);
                        runtime.set_surface_logical_size(surface, width, height);
                        st.configure(phys_w, phys_h, st.scale);
                        let viewport = st.viewport_logical();
                        let scale = st.scale;
                        let mut cx = UpdateCx::new(surface);
                        cx.breakpoint = Some(st.breakpoint());
                        if surface == SurfaceId::PRIMARY {
                            app.on_breakpoint(st.breakpoint(), &mut cx);
                        }
                        let redraw = app.on_configure(surface, viewport, scale, &text, &mut cx);
                        if let Some(st) = surfaces.get_mut(&surface) {
                            mark_one(st, redraw);
                        }
                        apply_update_cx(cx, &mut pending_actions, &mut running);
                    }
                }
                RuntimeEvent::Scale { surface, scale } => {
                    active_scale = scale;
                    if let Some(st) = surfaces.get_mut(&surface) {
                        if st.scale != scale {
                            let (lw, lh) = st.logical_size;
                            let phys_w = scale.to_physical_u32(lw as f32).max(1);
                            let phys_h = scale.to_physical_u32(lh as f32).max(1);
                            runtime.set_surface_logical_size(surface, lw, lh);
                            runtime.resize_surface(surface, phys_w, phys_h);
                            st.configure(phys_w, phys_h, scale);
                            let viewport = st.viewport_logical();
                            let mut cx = UpdateCx::new(surface);
                            cx.breakpoint = Some(st.breakpoint());
                            let redraw = app.on_configure(surface, viewport, scale, &text, &mut cx);
                            if let Some(st) = surfaces.get_mut(&surface) {
                                mark_one(st, redraw);
                                st.view_dirty = true;
                            }
                            apply_update_cx(cx, &mut pending_actions, &mut running);
                        }
                    } else if buffer_surfaces.contains(&surface) {
                        let mut cx = UpdateCx::new(surface);
                        let _ = app.on_configure(surface, Size::ZERO, scale, &text, &mut cx);
                        apply_update_cx(cx, &mut pending_actions, &mut running);
                    }
                }
                RuntimeEvent::Theme {
                    surface: None,
                    tokens,
                } => {
                    for st in surfaces.values_mut() {
                        st.apply_tokens(tokens);
                    }
                    let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                    app.on_theme(&tokens, &mut cx);
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::Theme {
                    surface: Some(sid),
                    tokens,
                } => {
                    if let Some(st) = surfaces.get_mut(&sid) {
                        st.apply_tokens(tokens);
                    }
                }
                RuntimeEvent::Layout { compact } => {
                    let bp = breakpoint_from_compact(compact);
                    for st in surfaces.values_mut() {
                        st.set_output_breakpoint(Some(bp));
                    }
                    let primary_bp = surfaces
                        .get(&SurfaceId::PRIMARY)
                        .map(|st| st.breakpoint())
                        .unwrap_or(bp);
                    let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                    cx.breakpoint = Some(primary_bp);
                    app.on_breakpoint(primary_bp, &mut cx);
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::Close { surface } | RuntimeEvent::PopupDone { surface } => {
                    let mut cx = UpdateCx::new(surface);
                    app.on_surface_close(surface, &mut cx);
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::Frame { surface } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        st.frame_pending = false;
                    }
                    let mut cx = UpdateCx::new(surface);
                    let redraw = app.on_frame_shown(surface, &mut cx);
                    if let Some(st) = surfaces.get_mut(&surface) {
                        mark_one(st, redraw);
                    }
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::PointerEnter { surface, x, y }
                | RuntimeEvent::PointerMotion { surface, x, y }
                    if buffer_surfaces.contains(&surface) =>
                {
                    buffer_pointer = Point::new(x as f32, y as f32);
                    if buffer_long_press.is_some_and(|(_, press)| press.moved(buffer_pointer)) {
                        buffer_long_press = None;
                    }
                }
                RuntimeEvent::PointerLeave { surface } if buffer_surfaces.contains(&surface) => {
                    buffer_long_press = None;
                }
                RuntimeEvent::PointerButton {
                    surface,
                    button,
                    pressed,
                } if buffer_surfaces.contains(&surface) => {
                    let button = PointerButton::from_raw(button);
                    if button == PointerButton::Left {
                        buffer_long_press = (pressed && app.buffer_has_long_press(surface))
                            .then(|| (surface, LongPress::new(buffer_pointer, Instant::now())));
                    }
                    if pressed {
                        let mut cx = UpdateCx::new(surface);
                        let redraw = app.on_buffer_press(
                            surface,
                            button,
                            buffer_pointer.x,
                            buffer_pointer.y,
                            &mut cx,
                        );
                        app_redraw = app_redraw.max(redraw);
                        apply_update_cx(cx, &mut pending_actions, &mut running);
                    }
                }
                RuntimeEvent::PointerEnter { surface, x, y } => {
                    let msgs = if let Some(st) = surfaces.get_mut(&surface) {
                        let p = Point::new(x as f32, y as f32);
                        st.input.pointer_enter(&mut st.tree, p)
                    } else {
                        Vec::new()
                    };
                    dispatch_messages(
                        &mut app,
                        surface,
                        msgs,
                        &mut surfaces,
                        &mut pending_actions,
                        &mut running,
                    );
                }
                RuntimeEvent::PointerLeave { surface } => {
                    let msgs = match surfaces.get_mut(&surface) {
                        Some(st) => st.input.pointer_leave(&mut st.tree),
                        None => Vec::new(),
                    };
                    dispatch_messages(
                        &mut app,
                        surface,
                        msgs,
                        &mut surfaces,
                        &mut pending_actions,
                        &mut running,
                    );
                }
                RuntimeEvent::PointerMotion { surface, x, y } => {
                    let msgs = if let Some(st) = surfaces.get_mut(&surface) {
                        let p = Point::new(x as f32, y as f32);
                        st.input.pointer_motion(&mut st.tree, p)
                    } else {
                        Vec::new()
                    };
                    dispatch_messages(
                        &mut app,
                        surface,
                        msgs,
                        &mut surfaces,
                        &mut pending_actions,
                        &mut running,
                    );
                }
                RuntimeEvent::PointerButton {
                    surface,
                    button,
                    pressed,
                } => {
                    let now = Instant::now();
                    let msgs = if let Some(st) = surfaces.get_mut(&surface) {
                        st.input.pointer_button(
                            &mut st.tree,
                            PointerButton::from_raw(button),
                            pressed,
                            now,
                        )
                    } else {
                        Vec::new()
                    };
                    dispatch_messages(
                        &mut app,
                        surface,
                        msgs,
                        &mut surfaces,
                        &mut pending_actions,
                        &mut running,
                    );
                }
                RuntimeEvent::PointerAxis {
                    surface,
                    axis,
                    value,
                } => {
                    let now = Instant::now();
                    let mut msgs = Vec::new();
                    if let Some(st) = surfaces.get_mut(&surface) {
                        let ax = if axis == 1 {
                            Axis::Horizontal
                        } else {
                            Axis::Vertical
                        };
                        match st.input.axis_msg(&st.tree, value as f32) {
                            Some(msg) => msgs.push(msg),
                            None => {
                                let target = st
                                    .input
                                    .pointer()
                                    .and_then(|p| st.tree.scroll_target_at(p, ax));
                                if st.input.pointer_axis(
                                    &mut st.tree,
                                    ax,
                                    value as f32,
                                    now,
                                    st.motion_policy,
                                ) && let Some(target) = target
                                {
                                    msgs.extend(st.tree.scroll_position_msg(target));
                                }
                            }
                        }
                    }
                    dispatch_messages(
                        &mut app,
                        surface,
                        msgs,
                        &mut surfaces,
                        &mut pending_actions,
                        &mut running,
                    );
                }
                RuntimeEvent::KeyboardEnter { surface }
                | RuntimeEvent::KeyboardLeave { surface } => {
                    let focused = matches!(ev, RuntimeEvent::KeyboardEnter { .. });
                    key_repeat.cancel();
                    if !focused && let Some(xkb) = &mut keymap {
                        xkb.reset_compose();
                    }
                    let mut cx = UpdateCx::new(surface);
                    let redraw = app.on_keyboard_focus(focused, &mut cx);
                    if let Some(st) = surfaces.get_mut(&surface) {
                        mark_one(st, redraw);
                    }
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                } => {
                    raw_modifiers = (depressed, latched, locked, group);
                    modifiers = Modifiers::from_wayland_full(depressed, latched, locked, group);
                    if let Some(xkb) = &mut keymap {
                        xkb.update_modifiers(depressed, latched, locked, group);
                    }
                    for st in surfaces.values_mut() {
                        st.input.set_modifiers(modifiers);
                    }
                }
                RuntimeEvent::RepeatInfo { rate, delay } => key_repeat.set_info(rate, delay),
                RuntimeEvent::Keymap(text) => {
                    let mut xkb = event::XkbInput::from_xkb_text(&text);
                    let (depressed, latched, locked, group) = raw_modifiers;
                    xkb.update_modifiers(depressed, latched, locked, group);
                    keymap = Some(xkb);
                }
                RuntimeEvent::A11ySubscribe { surface, on } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        st.a11y_reported = on.then(|| st.tree.semantic_revision());
                    }
                }
                RuntimeEvent::A11ySnapshotRequest { serial, surface } => {
                    // Built only now, sent once, and dropped.
                    let bytes = match surfaces.get(&surface) {
                        Some(st) => a11y::encode(&st.tree),
                        None => a11y::encode_empty(),
                    };
                    if let Some(stats) = &options.stats {
                        stats.a11y_snapshots.fetch_add(1, Ordering::Relaxed);
                    }
                    match runtime.a11y_snapshot(serial, &bytes) {
                        Ok(()) => {}
                        // No memfd (out of memory or descriptors): the
                        // compositor's deadline answers the consumer.
                        Err(error) if is_disconnect(&error) => return Err(error),
                        Err(_) => {}
                    }
                }
                RuntimeEvent::A11yPerform {
                    serial,
                    surface,
                    node,
                    generation,
                    action,
                    value,
                } => {
                    let action = a11y::Action::from_wire(action);
                    let outcome = match (surface.and_then(|sid| surfaces.get(&sid)), action) {
                        (Some(st), Some(action)) => {
                            let value =
                                (action == a11y::Action::SetValue).then_some(value.as_str());
                            // Refused unless the tree is still the one the
                            // consumer read (M1).
                            a11y::perform_at(&st.tree, generation, node, action, value)
                                .map(|msg| (action, msg))
                        }
                        _ => Err(a11y::Refusal::Unknown),
                    };
                    let code = match outcome {
                        Ok(_) => client::protocol::A11Y_PERFORMED_OK,
                        Err(refusal) => refusal.performed_code(),
                    };
                    runtime.a11y_performed(serial, code)?;
                    if let (Ok((action, msg)), Some(surface)) = (outcome, surface) {
                        if action == a11y::Action::Focus
                            && let Some(st) = surfaces.get_mut(&surface)
                        {
                            st.input
                                .set_focused(&mut st.tree, Some(tree::WidgetId(node)), true);
                        }
                        // The node's own message, through the same path
                        // as a real click.
                        dispatch_messages(
                            &mut app,
                            surface,
                            msg.into_iter().collect(),
                            &mut surfaces,
                            &mut pending_actions,
                            &mut running,
                        );
                    }
                }
                RuntimeEvent::Protocol { opcode, body } => {
                    let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                    let redraw = app.on_protocol(opcode, &body, &mut cx);
                    app_redraw = app_redraw.max(redraw);
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::DragEnter {
                    surface,
                    x,
                    y,
                    mime_types,
                    source_actions,
                } => {
                    let point = Point::new(x as f32, y as f32);
                    let mut cx = UpdateCx::new(surface);
                    cx.pointer = Some(point);
                    cx.modifiers = modifiers;
                    cx.breakpoint = surfaces.get(&surface).map(|st| st.breakpoint());
                    let redraw = if app.accepts_files() {
                        let files = mime_types.iter().any(|mime| mime == dnd::MIME_URI_LIST);
                        if files {
                            cx.accept_drag(
                                Some(dnd::MIME_URI_LIST.to_owned()),
                                dnd::action::COPY,
                                dnd::action::COPY,
                            );
                        } else {
                            cx.accept_drag(None, dnd::action::NONE, dnd::action::NONE);
                        }
                        set_file_hover(&mut file_hover, files, &mut surfaces);
                        Redraw::None
                    } else {
                        app.on_drag_enter(surface, point, &mime_types, source_actions, &mut cx)
                    };
                    if let Some(st) = surfaces.get_mut(&surface) {
                        mark_one(st, redraw);
                    }
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::DragMotion { surface, x, y } => {
                    let point = Point::new(x as f32, y as f32);
                    let mut cx = UpdateCx::new(surface);
                    cx.pointer = Some(point);
                    cx.modifiers = modifiers;
                    cx.breakpoint = surfaces.get(&surface).map(|st| st.breakpoint());
                    let redraw = if app.accepts_files() {
                        Redraw::None
                    } else {
                        app.on_drag_motion(surface, point, &mut cx)
                    };
                    if let Some(st) = surfaces.get_mut(&surface) {
                        mark_one(st, redraw);
                    }
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::DragLeave { surface } => {
                    let mut cx = UpdateCx::new(surface);
                    cx.modifiers = modifiers;
                    cx.breakpoint = surfaces.get(&surface).map(|st| st.breakpoint());
                    let redraw = if app.accepts_files() {
                        set_file_hover(&mut file_hover, false, &mut surfaces);
                        Redraw::None
                    } else {
                        app.on_drag_leave(surface, &mut cx)
                    };
                    if let Some(st) = surfaces.get_mut(&surface) {
                        mark_one(st, redraw);
                    }
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::DragFinished { cancelled, action } => {
                    let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                    cx.modifiers = modifiers;
                    let redraw = app.on_drag_finished(cancelled, action, &mut cx);
                    app_redraw = app_redraw.max(redraw);
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                RuntimeEvent::TextInput {
                    delete,
                    commit,
                    preedit,
                } => {
                    if let Some(surface) = runtime.text_input_surface() {
                        apply_text_input(
                            &mut app,
                            surface,
                            delete,
                            commit,
                            preedit,
                            &mut surfaces,
                            &mut pending_actions,
                            &mut running,
                        );
                    }
                }
                RuntimeEvent::Key {
                    surface,
                    key,
                    pressed,
                } => {
                    key_repeat.key(surface, key, pressed, Instant::now());
                    let events = match &mut keymap {
                        Some(xkb) => xkb.translate(key, pressed, modifiers),
                        None => vec![KeyEvent::new(key, pressed, modifiers)],
                    };
                    for key_event in events {
                        dispatch_key(
                            &mut app,
                            surface,
                            key_event,
                            &mut surfaces,
                            &mut pending_actions,
                            &mut running,
                        );
                    }
                }
            }
        }

        if !running {
            break;
        }

        // Do not deliver an old paste if input requested a different one or
        // removed its editor. The queued action drops the old read descriptor.
        if !pending_actions.iter().any(|action| {
            matches!(
                action,
                SurfaceAction::RequestClipboard | SurfaceAction::CancelClipboard
            )
        }) {
            match runtime.take_clipboard_text() {
                Ok(Some(clip_text)) => {
                    let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                    let redraw = app.on_clipboard(clip_text, &mut cx);
                    app_redraw = app_redraw.max(redraw);
                    apply_update_cx(cx, &mut pending_actions, &mut running);
                }
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                Err(error) => return Err(error),
            }
        }

        match runtime.take_drop_data() {
            Ok(Some(drop_payload)) => {
                let point = Point::new(drop_payload.x as f32, drop_payload.y as f32);
                let paths = if drop_payload.mime == dnd::MIME_URI_LIST {
                    dnd::decode_uri_list(&drop_payload.bytes)
                } else {
                    Vec::new()
                };
                let mut cx = UpdateCx::new(drop_payload.surface);
                cx.pointer = Some(point);
                cx.modifiers = modifiers;
                cx.breakpoint = surfaces
                    .get(&drop_payload.surface)
                    .map(|st| st.breakpoint());
                let redraw = if app.accepts_files() {
                    set_file_hover(&mut file_hover, false, &mut surfaces);
                    if paths.is_empty() {
                        Redraw::None
                    } else {
                        app.on_files(paths, &mut cx)
                    }
                } else {
                    app.on_drop(
                        drop_payload.surface,
                        point,
                        drop_payload.action,
                        paths,
                        &mut cx,
                    )
                };
                if let Some(st) = surfaces.get_mut(&drop_payload.surface) {
                    mark_one(st, redraw);
                }
                apply_update_cx(cx, &mut pending_actions, &mut running);
            }
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
            Err(error) => return Err(error),
        }

        // 2. Reload a changed configuration, then dispatch ready
        //    App::sources() (they follow the watcher in the poll set).
        let first_app_source = usize::from(config_watch.is_some());
        if first_app_source == 1
            && last_wait.is_extra_ready(0)
            && let (Some(watch), Some(settings)) = (&mut config_watch, &mut settings)
        {
            match watch.changed() {
                Ok(true) => match settings.reload() {
                    Ok(_) => {}
                    Err(error) => {
                        let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                        let redraw = app.on_config_error(&error, &mut cx);
                        app_redraw = app_redraw.max(redraw);
                        apply_update_cx(cx, &mut pending_actions, &mut running);
                    }
                },
                Ok(false) => {}
                Err(error) => {
                    // A watch that cannot be read would wake the loop forever.
                    eprintln!("crystal-ui: configuration watch failed: {error}");
                    config_watch = None;
                }
            }
        }
        for (i, source_id) in extra_source_ids.iter().copied().enumerate() {
            if last_wait.is_extra_ready(first_app_source + i) {
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                let redraw = app.on_source(source_id, &mut cx);
                app_redraw = app_redraw.max(redraw);
                apply_update_cx(cx, &mut pending_actions, &mut running);
            }
        }

        // 3. Dispatch expired deadlines (app, long-press, scrollbar, animations).
        let now = Instant::now();
        if let Some(deadline) = app.next_deadline()
            && now >= deadline
        {
            let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
            cx.frame_unseen = surfaces
                .get(&SurfaceId::PRIMARY)
                .is_some_and(|st| st.frame_pending);
            let redraw = app.on_deadline(now, &mut cx);
            app_redraw = app_redraw.max(redraw);
            apply_update_cx(cx, &mut pending_actions, &mut running);
        }

        if let Some((surface, key)) = key_repeat.due(now) {
            if surfaces.contains_key(&surface) {
                let events = match &mut keymap {
                    Some(xkb) => xkb.translate(key, true, modifiers),
                    None => vec![KeyEvent::new(key, true, modifiers)],
                };
                for key_event in events {
                    dispatch_key(
                        &mut app,
                        surface,
                        key_event,
                        &mut surfaces,
                        &mut pending_actions,
                        &mut running,
                    );
                }
            } else {
                key_repeat.cancel();
            }
        }

        if let Some((surface, press)) = buffer_long_press
            && now >= press.deadline
        {
            buffer_long_press = None;
            if buffer_surfaces.contains(&surface) {
                let mut cx = UpdateCx::new(surface);
                app_redraw =
                    app_redraw.max(app.on_buffer_long_press(surface, press.origin, &mut cx));
                apply_update_cx(cx, &mut pending_actions, &mut running);
            }
        }

        // The focused field's caret blinks without the app. Only the
        // surface the text input entered is redrawn, when it is known.
        if let Some(field) = widgets::input_field()
            && field.deadline().is_some_and(|due| now >= due)
        {
            let redraw = field.tick(now);
            match runtime
                .text_input_surface()
                .and_then(|sid| surfaces.get_mut(&sid))
            {
                Some(st) => mark_one(st, redraw),
                None => app_redraw = app_redraw.max(redraw),
            }
        }

        // A configuration read from disk or saved by the app this turn.
        if let Some(settings) = &mut settings
            && settings.take_change()
        {
            let next = Look::of(Some(settings.current()));
            if next != look {
                look = next;
                look.apply_globals();
                for st in surfaces.values_mut() {
                    look.apply(st);
                }
            }
            let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
            let redraw = app.on_config(settings, &mut cx);
            app_redraw = app_redraw.max(redraw);
            apply_update_cx(cx, &mut pending_actions, &mut running);
        }

        let surface_ids: Vec<SurfaceId> = surfaces.keys().copied().collect();
        for sid in surface_ids {
            let lp_msgs = if let Some(st) = surfaces.get_mut(&sid) {
                st.tree.tick_scrollbars(now, st.motion_policy);
                let animated = st.animator.tick(now);
                for wid in animated {
                    if let Some(idx) = st.tree.index_of(wid) {
                        st.tree.mark_paint_dirty(idx);
                    }
                }
                st.input.check_deadlines(&mut st.tree, now)
            } else {
                Vec::new()
            };
            dispatch_messages(
                &mut app,
                sid,
                lp_msgs,
                &mut surfaces,
                &mut pending_actions,
                &mut running,
            );
        }

        mark_all(&mut surfaces, app_redraw);

        // Apply pending surface open/close/invalidate requests from UpdateCx.
        process_surface_actions(
            &mut runtime,
            &mut surfaces,
            &mut buffer_surfaces,
            &mut pending_actions,
            active_scale,
            &mut text,
            look,
        )?;

        if !running {
            break;
        }

        // 4. Rebuild `view()` for any dirty surface.
        for (&sid, st) in &mut surfaces {
            if st.configured && st.view_dirty {
                let mut cx = ViewCx {
                    surface: sid,
                    theme: &st.theme,
                    viewport: st.viewport_logical(),
                    scale: st.scale,
                    breakpoint: st.breakpoint(),
                    motion_policy: st.motion_policy,
                    _marker: PhantomData,
                };
                let mut node = app.view_surface(sid, &mut cx);
                if sid == SurfaceId::PRIMARY && app.accepts_files() {
                    node = drop_frame(node, file_hover);
                }
                st.reconcile(node);
            }
        }

        // 4b. Fit content-sized shell surfaces and place them.
        for (&sid, st) in &mut surfaces {
            let Some(fit) = st.fit else {
                continue;
            };
            if !st.configured || !(st.fit_dirty || st.tree.has_layout_dirty()) {
                continue;
            }
            st.fit_dirty = false;
            let bp = st.breakpoint();
            let width = st.viewport_logical().width;
            let size = natural_size(&mut st.tree, width, st.scale, bp, &text, &st.theme);
            let height_px = st.scale.to_physical_ceil_u32(size.height).max(1);
            let height = st.scale.to_logical_f32(height_px as f32).round().max(1.0) as i32;
            if height_px != st.viewport_px.1 {
                let width_px = st.viewport_px.0;
                st.logical_size.1 = height as u32;
                runtime.set_surface_logical_size(sid, st.logical_size.0, st.logical_size.1);
                runtime.resize_surface(sid, width_px, height_px);
                st.configure(width_px, height_px, st.scale);
                // The size follows the view; it need not be rebuilt for it.
                st.view_dirty = false;
            }
            let y = if fit.from_bottom {
                fit.y - height
            } else {
                fit.y
            };
            if st.placed != Some((fit.x, y)) {
                st.placed = Some((fit.x, y));
                runtime.set_shell_position(sid, fit.x, y)?;
            }
        }

        // 5. Render & commit only dirty surfaces whose previous frame completed.
        let now = Instant::now();
        for (&sid, st) in &mut surfaces {
            if !st.configured || st.frame_pending || !st.has_pending_work() {
                continue;
            }
            let (slot, frame) = if st.direct_shm {
                let Some((slot, frame)) =
                    runtime.paint_shm(sid, st.viewport_px, st.argb, |pixels, stale, zeroed| {
                        st.render_into(&mut text, &mut icons, now, pixels, stale, zeroed)
                    })?
                else {
                    continue;
                };
                (Some(slot), frame)
            } else {
                (None, st.render(&mut text, &mut icons, now))
            };
            if frame.glass_regions_changed {
                runtime.set_glass_regions(sid, st.glass_regions())?;
            }
            // A window private as a whole says so before its first commit,
            // so the agent never lists it (L2).
            if !st.a11y_private_sent && a11y::root_private(&st.tree) {
                st.a11y_private_sent = true;
                runtime.a11y_set_private(sid)?;
            }
            if !frame.damage.is_empty() {
                if let Some(slot) = slot {
                    runtime.present_shm(sid, slot, &frame.damage)?;
                } else {
                    runtime.commit_damage(
                        sid,
                        frame.width,
                        frame.height,
                        st.argb,
                        st.pixels(),
                        &frame.damage,
                        st.opacity,
                    )?;
                }
                st.frame_pending = true;
                if let Some(stats) = &options.stats {
                    stats.frames_committed.fetch_add(1, Ordering::Relaxed);
                }
                // At most one `changed` per committed frame, and only when
                // the frame changed what a reader sees.
                if let Some(reported) = st.a11y_reported.as_mut() {
                    let revision = st.tree.semantic_revision();
                    if *reported != revision {
                        *reported = revision;
                        runtime.a11y_changed(sid)?;
                        if let Some(stats) = &options.stats {
                            stats.a11y_changes.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            } else if frame.glass_regions_changed {
                runtime.commit_surface_only(sid)?;
            }
        }

        // The focused text field's state for the input method, rebuilt
        // only when its text, caret, or place changed.
        let field = widgets::input_field();
        let field_key = field
            .as_ref()
            .zip(runtime.text_input_surface())
            .map(|(field, surface)| (field.input_state(), surface));
        if field_key != text_input_key {
            text_input_key = field_key;
            text_input_wanted = field
                .zip(field_key)
                .map(|(field, (input, surface))| text_input_state(&field, input, surface));
        }
        let wanted = text_input_wanted.clone().or_else(|| {
            let surface = runtime.text_input_surface()?;
            app.text_entry(surface)
                .map(|entry| entry_input_state(&entry, surface))
        });
        runtime.sync_text_input(wanted)?;

        // 6. Compute earliest deadline (None when completely idle).
        let now = Instant::now();
        let mut deadline = app.next_deadline();
        if let Some(blink) = widgets::input_field().and_then(|field| field.deadline()) {
            deadline = Some(deadline.map_or(blink, |d| d.min(blink)));
        }
        if let Some((_, press)) = buffer_long_press {
            deadline = Some(deadline.map_or(press.deadline, |d| d.min(press.deadline)));
        }
        if let Some(next) = key_repeat.deadline() {
            deadline = Some(deadline.map_or(next, |d| d.min(next)));
        }
        for st in surfaces.values() {
            if let Some(lp) = st.input.next_deadline() {
                deadline = Some(deadline.map_or(lp, |d| d.min(lp)));
            }
            if !st.frame_pending {
                if let Some(anim) = st.animator.next_deadline(now, st.motion_policy) {
                    deadline = Some(deadline.map_or(anim, |d| d.min(anim)));
                }
                if let Some(sb) = st.tree.next_scrollbar_deadline(now, st.motion_policy) {
                    deadline = Some(deadline.map_or(sb, |d| d.min(sb)));
                }
            }
        }
        let timeout = deadline.map(|d| d.saturating_duration_since(now));

        // 7. Block in `crystal_sys::poll::wait` until next real event or deadline.
        extra_source_ids.clear();
        {
            let app_sources = app.sources();
            extra_source_ids.extend(app_sources.iter().map(|source| source.id));
            last_wait = match &config_watch {
                Some(watch) => {
                    let mut sources = SourceSet::single(Source::new(
                        u32::MAX,
                        crystal_sys::fd::AsFd::as_fd(watch),
                    ));
                    for source in app_sources.iter() {
                        sources.push(*source);
                    }
                    runtime.wait(&sources, timeout)?
                }
                None => runtime.wait(&app_sources, timeout)?,
            };
        }
        if let Some(stats) = &options.stats {
            stats.poll_wakeups.fetch_add(1, Ordering::Relaxed);
        }
    }

    Ok(())
}

fn is_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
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

/// Bytes of surrounding text sent to the input method (the protocol's
/// limit is 4000).
const SURROUNDING_BYTES: usize = 3900;

/// What the input method is told about `field`: masked fields are
/// passwords and their text is never sent.
fn text_input_state(
    field: &widgets::TextArea,
    input: widgets::FieldInput,
    surface: SurfaceId,
) -> client::TextInputState {
    // zwp_text_input_v3: hidden_text, sensitive_data, multiline; password.
    let (hint, purpose) = if input.masked {
        (0x40 | 0x80, 8)
    } else if input.multiline {
        (0x200, 0)
    } else {
        (0, 0)
    };
    client::TextInputState {
        surface,
        surrounding: (!input.masked).then(|| field.surrounding(SURROUNDING_BYTES)),
        hint,
        purpose,
        cursor: input.caret.map(|caret| {
            (
                caret.x.round() as i32,
                caret.y.round() as i32,
                caret.width.round().max(1.0) as i32,
                caret.height.round().max(1.0) as i32,
            )
        }),
    }
}

/// What the input method is told about an app-kept entry.
fn entry_input_state(entry: &TextEntry, surface: SurfaceId) -> client::TextInputState {
    let (hint, purpose) = if entry.masked {
        (0x40 | 0x80, 8)
    } else if entry.terminal {
        (0, 13)
    } else if entry.multiline {
        (0x200, 0)
    } else {
        (0, 0)
    };
    client::TextInputState {
        surface,
        surrounding: entry
            .surrounding
            .clone()
            .filter(|(text, _, _)| !entry.masked && text.len() <= SURROUNDING_BYTES),
        hint,
        purpose,
        cursor: entry.caret.map(|caret| {
            (
                caret.x.round() as i32,
                caret.y.round() as i32,
                caret.width.round().max(1.0) as i32,
                caret.height.round().max(1.0) as i32,
            )
        }),
    }
}

/// Applies the input method's changes to the focused field the way typing
/// would: deletions as Backspace and Delete, committed text as typed
/// characters (so the app's own change handling runs), then the composed
/// text at the caret.
#[allow(clippy::too_many_arguments)]
fn apply_text_input<A: App>(
    app: &mut A,
    surface: SurfaceId,
    delete: (u32, u32),
    commit: Option<String>,
    preedit: Option<(String, Option<usize>)>,
    surfaces: &mut BTreeMap<SurfaceId, SurfaceState<A::Msg>>,
    pending_actions: &mut Vec<SurfaceAction>,
    running: &mut bool,
) {
    let typed = |key: Key, code: u32, text: Option<char>| KeyEvent {
        key,
        code,
        pressed: true,
        modifiers: Modifiers::default(),
        text,
        mapped: text,
        shortcut: None,
    };
    if delete != (0, 0)
        && let Some(field) = widgets::input_field()
    {
        let (before, after) = field.chars_around(delete.0 as usize, delete.1 as usize);
        for _ in 0..before {
            let event = typed(Key::Backspace, 14, None);
            dispatch_key(app, surface, event, surfaces, pending_actions, running);
        }
        for _ in 0..after {
            let event = typed(Key::Delete, 111, None);
            dispatch_key(app, surface, event, surfaces, pending_actions, running);
        }
    }
    for ch in commit.iter().flat_map(|text| text.chars()) {
        let event = match ch {
            '\n' => typed(Key::Enter, 28, None),
            '\t' => typed(Key::Tab, 15, None),
            ch => typed(Key::Raw(0), 0, Some(ch)),
        };
        dispatch_key(app, surface, event, surfaces, pending_actions, running);
    }
    if let Some(field) = widgets::input_field() {
        if field.set_preedit(preedit)
            && let Some(st) = surfaces.get_mut(&surface)
        {
            mark_one(st, Redraw::View);
        }
    } else {
        let mut cx = UpdateCx::new(surface);
        let redraw = app.on_preedit(surface, preedit, &mut cx);
        if let Some(st) = surfaces.get_mut(&surface) {
            mark_one(st, redraw);
        }
        apply_update_cx(cx, pending_actions, running);
    }
}

/// Offers a key event to the app, then (unless it consumed it) to the
/// focused widget, and dispatches what the widget produced.
fn dispatch_key<A: App>(
    app: &mut A,
    surface: SurfaceId,
    event: KeyEvent,
    surfaces: &mut BTreeMap<SurfaceId, SurfaceState<A::Msg>>,
    pending_actions: &mut Vec<SurfaceAction>,
    running: &mut bool,
) {
    let mut cx = UpdateCx::new(surface);
    let consumed = app.on_key(surface, &event, &mut cx);
    if let Some(redraw) = consumed
        && let Some(st) = surfaces.get_mut(&surface)
    {
        mark_one(st, redraw);
    }
    apply_update_cx(cx, pending_actions, running);
    let msgs = match surfaces.get_mut(&surface) {
        Some(st) if consumed.is_none() => st.input.key(&mut st.tree, event.key, event.pressed),
        _ => Vec::new(),
    };
    dispatch_messages(app, surface, msgs, surfaces, pending_actions, running);
}

fn dispatch_messages<A: App>(
    app: &mut A,
    surface: SurfaceId,
    msgs: Vec<A::Msg>,
    surfaces: &mut BTreeMap<SurfaceId, SurfaceState<A::Msg>>,
    pending_actions: &mut Vec<SurfaceAction>,
    running: &mut bool,
) {
    for msg in msgs {
        let mut cx = UpdateCx::new(surface);
        if let Some(state) = surfaces.get(&surface) {
            cx.pointer = state.input.pointer();
            cx.modifiers = state.input.modifiers();
            cx.breakpoint = Some(state.breakpoint());
        }
        let redraw = app.update(msg, &mut cx);
        if let Some(st) = surfaces.get_mut(&surface) {
            mark_one(st, redraw);
        }
        apply_update_cx(cx, pending_actions, running);
    }
}

fn mark_one<Msg>(st: &mut SurfaceState<Msg>, redraw: Redraw) {
    match redraw {
        Redraw::None => {}
        Redraw::Paint => st.tree.mark_all_paint_dirty(),
        Redraw::View => st.view_dirty = true,
    }
}

fn mark_all<Msg>(surfaces: &mut BTreeMap<SurfaceId, SurfaceState<Msg>>, redraw: Redraw) {
    if redraw != Redraw::None {
        for st in surfaces.values_mut() {
            mark_one(st, redraw);
        }
    }
}

fn apply_update_cx(cx: UpdateCx, pending_actions: &mut Vec<SurfaceAction>, running: &mut bool) {
    if cx.quit {
        *running = false;
    }
    pending_actions.extend(cx.actions);
}

/// What the session configuration asks of every surface: the motion
/// policy, and (with a configuration) text size, bold text, and reduced
/// transparency.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    motion: MotionPolicy,
    text: Option<TextLook>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TextLook {
    scale: f32,
    bold: bool,
    reduce_transparency: bool,
    double_click: Duration,
}

impl Look {
    fn of(config: Option<&crystal_config::Config>) -> Self {
        Self {
            motion: config::motion_policy(config),
            text: config.map(|config| TextLook {
                scale: crystal_config::text_scale(config.preference("text_size", "Default")),
                bold: config.preference("bold_text", "off") == "on",
                reduce_transparency: config.blur == 0 || config.quick.power_saver,
                double_click: crystal_config::double_click(config),
            }),
        }
    }

    /// The parts that are not per surface: caret blinking and the
    /// double-click time.
    fn apply_globals(self) {
        widgets::set_steady_caret(!self.motion.enabled());
        if let Some(text) = self.text {
            event::set_double_click_duration(text.double_click);
        }
    }

    fn apply<Msg>(self, st: &mut SurfaceState<Msg>) {
        st.motion_policy = self.motion;
        let Some(text) = self.text else {
            return;
        };
        let relayout = st.theme.set_text_scale(text.scale) | st.theme.set_bold_text(text.bold);
        if relayout {
            st.tree.mark_all_layout_dirty();
        }
        if st.theme.set_reduce_transparency(text.reduce_transparency) {
            st.tree.mark_all_paint_dirty();
        }
    }
}

/// The primary surface's root inside the drop outline, lit while files
/// hover over the app ([`App::accepts_files`]). Always present, so the
/// tree keeps its shape and a hover repaints only the border.
fn drop_frame<Msg>(root: Node<Msg>, hover: bool) -> Node<Msg> {
    let frame = layout::PanelBox::new(root).with_radii(geom::Radii::ZERO);
    let frame = if hover {
        frame.with_border(theme::ColorToken::Accent)
    } else {
        frame
    };
    Node::panel_box(frame).fill_width().fill_height()
}

/// Lights or clears the drop outline, rebuilding the primary view only
/// when it changes.
fn set_file_hover<Msg>(
    hover: &mut bool,
    next: bool,
    surfaces: &mut BTreeMap<SurfaceId, SurfaceState<Msg>>,
) {
    if std::mem::replace(hover, next) != next
        && let Some(st) = surfaces.get_mut(&SurfaceId::PRIMARY)
    {
        st.view_dirty = true;
    }
}

fn breakpoint_from_compact(compact: bool) -> Breakpoint {
    if compact {
        Breakpoint::Compact
    } else {
        Breakpoint::Desktop
    }
}

#[allow(clippy::too_many_arguments)]
fn process_surface_actions<Msg>(
    runtime: &mut WaylandRuntime,
    surfaces: &mut BTreeMap<SurfaceId, SurfaceState<Msg>>,
    buffer_surfaces: &mut BTreeSet<SurfaceId>,
    pending_actions: &mut Vec<SurfaceAction>,
    scale: Scale,
    text: &mut TextEngine,
    look: Look,
) -> io::Result<()> {
    let tokens = runtime.tokens();
    let output_breakpoint = runtime.compact().map(breakpoint_from_compact);
    for action in pending_actions.drain(..) {
        match action {
            SurfaceAction::Open(id, spec) => {
                if let std::collections::btree_map::Entry::Vacant(e) = surfaces.entry(id) {
                    runtime.create_surface(id, &spec)?;
                    runtime.set_surface_logical_size(id, spec.initial_size.0, spec.initial_size.1);
                    let pw = scale.to_physical_u32(spec.initial_size.0 as f32).max(1);
                    let ph = scale.to_physical_u32(spec.initial_size.1 as f32).max(1);
                    let mut st = SurfaceState::new_surface(id, pw, ph, scale, spec.argb, true);
                    st.logical_size = (spec.initial_size.0.max(1), spec.initial_size.1.max(1));
                    st.apply_tokens(tokens);
                    look.apply(&mut st);
                    st.set_output_breakpoint(output_breakpoint);
                    if matches!(
                        spec.role,
                        SurfaceRoleSpec::Raw | SurfaceRoleSpec::Shell { .. }
                    ) {
                        st.configure(pw, ph, scale);
                    }
                    e.insert(st);
                }
            }
            SurfaceAction::OpenBuffer(id, spec) => {
                if !surfaces.contains_key(&id) && buffer_surfaces.insert(id) {
                    runtime.create_surface(id, &spec)?;
                }
            }
            SurfaceAction::Close(id) => {
                let existed = surfaces.remove(&id).is_some() | buffer_surfaces.remove(&id);
                if existed {
                    runtime.destroy_surface(id)?;
                    crystal_sys::process::trim_heap();
                }
            }
            SurfaceAction::Invalidate(id, redraw) => {
                if let Some(st) = surfaces.get_mut(&id) {
                    mark_one(st, redraw);
                }
            }
            SurfaceAction::Commit {
                id,
                width,
                height,
                argb,
                pixels,
            } => {
                if buffer_surfaces.contains(&id) {
                    runtime.commit_buffer(id, width, height, argb, &pixels)?;
                }
                drop(pixels);
                crystal_sys::process::trim_heap();
            }
            SurfaceAction::Place(id, x, y) => runtime.set_shell_position(id, x, y)?,
            SurfaceAction::Resize(id, width, height) => {
                if let Some(st) = surfaces.get_mut(&id) {
                    let s = st.scale;
                    st.logical_size = (width.max(1), height.max(1));
                    let pw = s.to_physical_u32(width as f32).max(1);
                    let ph = s.to_physical_u32(height as f32).max(1);
                    runtime.set_surface_logical_size(id, width, height);
                    runtime.resize_surface(id, pw, ph);
                    st.configure(pw, ph, s);
                } else if buffer_surfaces.contains(&id) {
                    runtime.set_surface_logical_size(id, width, height);
                }
            }
            SurfaceAction::Title(id, title) => runtime.set_title(id, &title)?,
            SurfaceAction::Fullscreen(id, fullscreen) => runtime.set_fullscreen(id, fullscreen)?,
            SurfaceAction::Opacity(id, opacity) => {
                if let Some(st) = surfaces.get_mut(&id) {
                    st.set_opacity(opacity);
                }
            }
            SurfaceAction::Fit(id, fit) => {
                if let Some(st) = surfaces.get_mut(&id)
                    && st.fit != Some(fit)
                {
                    st.fit = Some(fit);
                    st.fit_dirty = true;
                }
            }
            SurfaceAction::ShellRequest(opcode, args) => runtime.shell_request(opcode, &args)?,
            SurfaceAction::SetClipboard(text) => {
                let _ = runtime.set_clipboard_text(&text);
            }
            SurfaceAction::SetClipboardData(mime_types, bytes) => {
                let mimes: Vec<&str> = mime_types.iter().map(String::as_str).collect();
                let _ = runtime.set_clipboard_data(&mimes, bytes);
            }
            SurfaceAction::CancelClipboard => runtime.cancel_clipboard(),
            SurfaceAction::RequestClipboard => {
                let _ = runtime.request_clipboard_text();
            }
            SurfaceAction::StartDrag {
                surface,
                paths,
                actions,
                label,
            } => {
                if let Some(st) = surfaces.get_mut(&surface) {
                    st.input.cancel_press(&mut st.tree);
                    mark_one(st, Redraw::Paint);
                }
                if !paths.is_empty() {
                    let uri_list = dnd::encode_uri_list(&paths).into_bytes();
                    let plain = dnd::encode_plain_paths(&paths).into_bytes();
                    let payloads = vec![
                        (dnd::MIME_URI_LIST.to_owned(), uri_list),
                        (dnd::MIME_TEXT_PLAIN.to_owned(), plain),
                    ];
                    let icon_buf = label
                        .as_deref()
                        .map(|text_label| render_drag_badge(text_label, &tokens, scale, text));
                    let icon = icon_buf.as_ref().map(|(w, h, px)| (*w, *h, px.as_slice()));
                    let _ = runtime.start_drag(surface, payloads, actions, icon);
                }
            }
            SurfaceAction::AcceptDrag {
                mime,
                actions,
                preferred,
            } => {
                let _ = runtime.accept_drag(mime.as_deref(), actions, preferred);
            }
        }
    }
    Ok(())
}

fn render_drag_badge(
    label: &str,
    tokens: &Tokens,
    scale: Scale,
    text: &mut TextEngine,
) -> (u32, u32, Vec<u32>) {
    let style = text::TextStyle::caption().with_ellipsis(true);
    let max_text_w = 180.0_f32;
    let layout = text.layout_text(label, style, Some(max_text_w), scale);
    let logical = layout.logical_size();
    let pad_x = 12.0_f32;
    let pad_y = 6.0_f32;
    let w_logical = (logical.width.min(max_text_w) + pad_x * 2.0).clamp(48.0, 220.0);
    let h_logical = (logical.height + pad_y * 2.0).max(28.0);
    let w = scale.to_physical_ceil_u32(w_logical).max(1);
    let h = scale.to_physical_ceil_u32(h_logical).max(1);
    let mut pixels = vec![0u32; w as usize * h as usize];
    let mut canvas = Canvas::new(&mut pixels, w, h);
    let rect = crystal_renderer::Rect {
        x: 0,
        y: 0,
        width: w,
        height: h,
    };
    let radius = scale.to_physical_u32(10.0);
    let border = scale.to_physical_u32(1.0).max(1);
    canvas.rounded_fill(rect, radius, tokens.window_panel);
    canvas.rounded_border(rect, radius, border, tokens.accent);
    let pad_x_px = scale.to_physical_i32(pad_x);
    let text_rect = crystal_renderer::Rect {
        x: pad_x_px,
        y: 0,
        width: w.saturating_sub(pad_x_px.max(0) as u32 * 2),
        height: h,
    };
    text.draw_layout(
        &mut canvas,
        text_rect,
        &layout,
        text::TextAlign::Start,
        tokens.text,
    );
    (w, h, pixels)
}

#[cfg(test)]
mod text_input_tests {
    use super::*;

    #[test]
    fn fields_tell_the_input_method_their_kind_and_never_a_password() {
        let notes = widgets::TextArea::new("héllo".into(), 1000);
        notes.set_focus(true);
        let state = text_input_state(&notes, notes.input_state(), SurfaceId::PRIMARY);
        assert_eq!(state.surrounding, Some(("héllo".into(), 0, 0)));
        assert_eq!((state.hint, state.purpose), (0x200, 0));
        let password = widgets::TextField::password();
        password.set_focus(true);
        password.insert_text("secret");
        let state = text_input_state(&password, password.input_state(), SurfaceId::PRIMARY);
        assert_eq!(state.surrounding, None);
        assert_eq!(state.purpose, 8);
        password.set_focus(false);
    }

    #[test]
    fn byte_deletions_become_character_keys_and_preedit_shows_once() {
        let field = widgets::TextArea::new(String::new(), 1000);
        field.insert_text("aé日b");
        field.set_selection(6, 6);
        // Five bytes before the caret are é and 日; one after is b.
        assert_eq!(field.chars_around(5, 1), (2, 1));
        assert!(field.set_preedit(Some(("に".into(), Some(3)))));
        assert!(!field.set_preedit(Some(("に".into(), Some(3)))));
        assert!(field.set_preedit(None));
        // Entries the app keeps: a terminal is said to be one.
        let entry = TextEntry {
            terminal: true,
            ..TextEntry::default()
        };
        let state = entry_input_state(&entry, SurfaceId::PRIMARY);
        assert_eq!((state.purpose, state.surrounding), (13, None));
    }
}

#[cfg(test)]
mod runner_hook_tests {
    use super::*;

    #[test]
    fn the_look_follows_the_configuration() {
        let mut config = crystal_config::Config {
            animations: false,
            ..Default::default()
        };
        config
            .preferences
            .insert("text_size".into(), "Larger".into());
        config.preferences.insert("bold_text".into(), "on".into());
        let look = Look::of(Some(&config));
        let mut st: SurfaceState<()> =
            SurfaceState::new(SurfaceId::PRIMARY, 64, 64, Scale::ONE, true);
        look.apply(&mut st);
        assert!(!st.motion_policy.enabled());
        assert!(st.theme.text_scale() > 1.0);
        // Without a configuration only the session decides, and the
        // theme is left alone.
        let bare = Look::of(None);
        assert!(bare.text.is_none());
        assert_eq!(bare.motion.enabled(), !config::animations_disabled());
    }

    #[test]
    fn the_drop_outline_keeps_the_tree_and_repaints_only_on_change() {
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let mut surface = HeadlessSurface::<()>::new(80, 60, Scale::ONE, font);
        let view = || Node::label(widgets::Label::new("drop here"));
        surface.render_node(drop_frame(view(), false));
        assert!(
            surface
                .render_node(drop_frame(view(), false))
                .damage
                .is_empty()
        );
        assert!(
            !surface
                .render_node(drop_frame(view(), true))
                .damage
                .is_empty()
        );
        assert!(
            surface
                .render_node(drop_frame(view(), true))
                .damage
                .is_empty()
        );

        let mut surfaces = BTreeMap::new();
        let mut st: SurfaceState<()> =
            SurfaceState::new(SurfaceId::PRIMARY, 8, 8, Scale::ONE, true);
        st.view_dirty = false;
        surfaces.insert(SurfaceId::PRIMARY, st);
        let mut hover = false;
        set_file_hover(&mut hover, false, &mut surfaces);
        assert!(!surfaces[&SurfaceId::PRIMARY].view_dirty);
        set_file_hover(&mut hover, true, &mut surfaces);
        assert!(hover && surfaces[&SurfaceId::PRIMARY].view_dirty);
    }

    #[test]
    fn an_editor_node_wraps_presses_and_drags_in_one_message() {
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let field = widgets::TextField::new("hello".into());
        let mut surface = HeadlessSurface::new(200, 40, Scale::ONE, font);
        surface.render_node(field.node_with(Some));
        surface.pointer_move(20.0, 10.0);
        let pressed = surface.pointer_button(PointerButton::Left, true);
        assert!(matches!(
            pressed.as_slice(),
            [Some(widgets::EditorPointer::Press(_))]
        ));
        let dragged = surface.pointer_move(30.0, 10.0);
        assert!(matches!(
            dragged.as_slice(),
            [Some(widgets::EditorPointer::Drag(_))]
        ));
    }
}
