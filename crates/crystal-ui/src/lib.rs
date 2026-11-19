//! Crystal's application framework (`plan/crystal_ui_framework.md`), shared by
//! the shell and core apps (Onyx, Lattice, Refract, Beryl):
//!
//! - [`App`] trait and multi-surface event-driven [`run`] / [`run_with_options`] loop
//! - Retained widget [`tree::Tree`] with stable [`tree::WidgetId`] diffing and damage tracking
//! - Cached two-pass [`layout`] (`Row`, `Column`, `Grid`, `Stack`, `Scroll`, `PanelBox`)
//! - Pointer/keyboard/focus/long-press/double-click [`event`] handling and [`event::Breakpoint`]
//! - Wrapped/clamped/ellipsized [`text`] layout with OpenType `tnum` tabular figures
//! - Adaptive [`theme`] consumer (`crystal_theme_v1`) and glass declarations (`crystal_glass_v1`)
//! - Font Awesome SVG [`icon`] rasterizer and 1 MB LRU cache
//! - Deadline-driven [`anim`] engine (`cubic-bezier(0.2, 0.8, 0.2, 1)`)
//! - Basic [`widgets`] (`Label`, `Icon`, `Button`, `IconButton`, `Chip`, `Divider`)

pub mod anim;
pub mod client;
pub mod dbus;
pub mod event;
pub mod geom;
pub mod icon;
pub mod layout;
pub mod text;
pub mod theme;
pub mod tree;
pub mod widgets;

use anim::{Animator, MotionPolicy};
use client::{RuntimeEvent, WaylandRuntime};
pub use client::{SurfaceId, SurfaceRoleSpec, SurfaceSpec};
use crystal_renderer::{Canvas, GlassRegion, Tokens};
use crystal_sys::fd::BorrowedFd;
use event::{Breakpoint, InputState, Key, Modifiers, PointerButton};
use geom::{DamageList, Point, Scale, Size};
use icon::IconCache;
use layout::{Axis, layout_tree, paint_tree};
use std::collections::BTreeMap;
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
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub id: u32,
    pub fd: BorrowedFd<'a>,
}

impl<'a> Source<'a> {
    pub const fn new(id: u32, fd: BorrowedFd<'a>) -> Self {
        Self { id, fd }
    }
}

/// Collection of [`Source`] descriptors returned by [`App::sources`].
/// Allocates zero heap memory when empty.
#[derive(Default)]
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

impl<'a, Msg> ViewCx<'a, Msg> {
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
    Close(SurfaceId),
    Invalidate(SurfaceId, Redraw),
}

/// Mutable action queue provided to [`App::update`], [`App::on_source`], and
/// [`App::on_deadline`].
pub struct UpdateCx {
    surface: SurfaceId,
    quit: bool,
    actions: Vec<SurfaceAction>,
    motion_policy: Option<MotionPolicy>,
    text_scale: Option<f32>,
    bold_text: Option<bool>,
    reduce_transparency: Option<bool>,
}

impl UpdateCx {
    fn new(surface: SurfaceId) -> Self {
        Self {
            surface,
            quit: false,
            actions: Vec::new(),
            motion_policy: None,
            text_scale: None,
            bold_text: None,
            reduce_transparency: None,
        }
    }

    pub fn surface(&self) -> SurfaceId {
        self.surface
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

    pub fn set_motion_policy(&mut self, policy: MotionPolicy) {
        self.motion_policy = Some(policy);
    }

    pub fn set_text_scale(&mut self, scale: f32) {
        self.text_scale = Some(scale);
    }

    pub fn set_bold_text(&mut self, bold: bool) {
        self.bold_text = Some(bold);
    }

    pub fn set_reduce_transparency(&mut self, reduce: bool) {
        self.reduce_transparency = Some(reduce);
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
    pub scale: Scale,
    pub argb: bool,
    pub clear_color: Option<u32>,
    pub configured: bool,
    pub view_dirty: bool,
    pub frame_pending: bool,
    pixels: Vec<u32>,
    damage: DamageList,
    last_glass_regions: Vec<GlassRegion>,
}

impl<Msg> SurfaceState<Msg> {
    pub fn new(id: SurfaceId, width: u32, height: u32, scale: Scale, argb: bool) -> Self {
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
            scale,
            argb,
            clear_color: None,
            configured: false,
            view_dirty: true,
            frame_pending: false,
            pixels: vec![0; w as usize * h as usize],
            damage: DamageList::new(),
            last_glass_regions: Vec::new(),
        }
    }

    pub fn viewport_logical(&self) -> Size {
        Size::new(
            self.scale.to_logical_f32(self.viewport_px.0 as f32),
            self.scale.to_logical_f32(self.viewport_px.1 as f32),
        )
    }

    pub fn breakpoint(&self) -> Breakpoint {
        Breakpoint::from_logical_width(self.viewport_logical().width)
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
        if self.pixels.len() != needed {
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
        let viewport = self.viewport_logical();
        let bp = self.breakpoint();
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
        if !damage_rects.is_empty() {
            let (w, h) = self.viewport_px;
            for &dmg in &damage_rects {
                clear_rect(&mut self.pixels, w, dmg, bg);
                let mut canvas = Canvas::new(&mut self.pixels, w, h);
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

fn clear_rect(pixels: &mut [u32], stride: u32, rect: crystal_renderer::Rect, fill: u32) {
    let x0 = rect.x.max(0) as usize;
    let y0 = rect.y.max(0) as usize;
    let x1 = (x0 + rect.width as usize).min(stride as usize);
    let max_rows = pixels.len() / stride.max(1) as usize;
    let y1 = (y0 + rect.height as usize).min(max_rows);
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

    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.surface
            .input
            .pointer_motion(&mut self.surface.tree, Point::new(x, y));
    }

    pub fn pointer_button(&mut self, button: PointerButton, pressed: bool) -> Vec<Msg> {
        self.surface
            .input
            .pointer_button(&mut self.surface.tree, button, pressed, self.now)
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
}

impl RunStats {
    pub fn poll_wakeups(&self) -> u64 {
        self.poll_wakeups.load(Ordering::Relaxed)
    }

    pub fn frames_committed(&self) -> u64 {
        self.frames_committed.load(Ordering::Relaxed)
    }
}

/// Optional configuration for [`run_with_options`].
#[derive(Clone, Default)]
pub struct RunOptions {
    pub wayland_socket: Option<PathBuf>,
    pub extra_surfaces: Vec<(SurfaceId, SurfaceSpec)>,
    pub scale: Scale,
    pub font_override: Option<Arc<[u8]>>,
    pub stats: Option<Arc<RunStats>>,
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
    mut app: A,
) -> io::Result<()> {
    let mut runtime = match &options.wayland_socket {
        Some(path) => WaylandRuntime::connect_to_path(path)?,
        None => WaylandRuntime::connect_default()?,
    };
    let mut text = match &options.font_override {
        Some(bytes) => {
            TextEngine::from_font(crystal_renderer::SoftwareFont::from_bytes(bytes.clone())?)
        }
        None => TextEngine::open_default()?,
    };
    let mut icons = IconCache::new();
    let initial_tokens = runtime.tokens();

    let mut surfaces: BTreeMap<SurfaceId, SurfaceState<A::Msg>> = BTreeMap::new();
    let mut init_list = vec![(SurfaceId::PRIMARY, primary)];
    init_list.extend(options.extra_surfaces);
    for (id, spec) in init_list {
        runtime.create_surface(id, &spec)?;
        let phys_w = options
            .scale
            .to_physical_u32(spec.initial_size.0 as f32)
            .max(1);
        let phys_h = options
            .scale
            .to_physical_u32(spec.initial_size.1 as f32)
            .max(1);
        let mut st = SurfaceState::new(id, phys_w, phys_h, options.scale, spec.argb);
        st.apply_tokens(initial_tokens);
        if matches!(spec.role, SurfaceRoleSpec::Raw) {
            st.configure(phys_w, phys_h, options.scale);
        }
        surfaces.insert(id, st);
    }

    let mut running = true;
    let mut last_wait = client::WaitResult::default();
    let mut extra_source_ids: Vec<u32> = Vec::new();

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
                RuntimeEvent::Configure {
                    surface,
                    width,
                    height,
                } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        st.configure(width, height, options.scale);
                    }
                }
                RuntimeEvent::Theme {
                    surface: None,
                    tokens,
                } => {
                    for st in surfaces.values_mut() {
                        st.apply_tokens(tokens);
                    }
                }
                RuntimeEvent::Theme {
                    surface: Some(sid),
                    tokens,
                } => {
                    if let Some(st) = surfaces.get_mut(&sid) {
                        st.apply_tokens(tokens);
                    }
                }
                RuntimeEvent::Close { surface } | RuntimeEvent::PopupDone { surface } => {
                    let mut cx = UpdateCx::new(surface);
                    app.on_surface_close(surface, &mut cx);
                    apply_update_cx(cx, &mut surfaces, &mut pending_actions, &mut running);
                }
                RuntimeEvent::Frame { surface } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        st.frame_pending = false;
                    }
                }
                RuntimeEvent::PointerEnter { surface, x, y } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        let p = st.scale.to_logical_point(x as f32, y as f32);
                        st.input.pointer_enter(&mut st.tree, p);
                    }
                }
                RuntimeEvent::PointerLeave { surface } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        st.input.pointer_leave(&mut st.tree);
                    }
                }
                RuntimeEvent::PointerMotion { surface, x, y } => {
                    if let Some(st) = surfaces.get_mut(&surface) {
                        let p = st.scale.to_logical_point(x as f32, y as f32);
                        st.input.pointer_motion(&mut st.tree, p);
                    }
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
                    if let Some(st) = surfaces.get_mut(&surface) {
                        let ax = if axis == 1 {
                            Axis::Horizontal
                        } else {
                            Axis::Vertical
                        };
                        st.input.pointer_axis(
                            &mut st.tree,
                            ax,
                            value as f32,
                            now,
                            st.motion_policy,
                        );
                    }
                }
                RuntimeEvent::KeyboardEnter { .. } | RuntimeEvent::KeyboardLeave { .. } => {}
                RuntimeEvent::Modifiers { depressed, locked } => {
                    let mods = Modifiers::from_wayland(depressed, locked);
                    for st in surfaces.values_mut() {
                        st.input.set_modifiers(mods);
                    }
                }
                RuntimeEvent::Key {
                    surface,
                    key,
                    pressed,
                } => {
                    let msgs = if let Some(st) = surfaces.get_mut(&surface) {
                        st.input.key(&mut st.tree, Key::from_evdev(key), pressed)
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
            }
        }

        if !running {
            break;
        }

        // 2. Dispatch ready App::sources().
        for (i, source_id) in extra_source_ids.iter().copied().enumerate() {
            if last_wait.is_extra_ready(i) {
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                let redraw = app.on_source(source_id, &mut cx);
                app_redraw = app_redraw.max(redraw);
                apply_update_cx(cx, &mut surfaces, &mut pending_actions, &mut running);
            }
        }

        // 3. Dispatch expired deadlines (app, long-press, scrollbar, animations).
        let now = Instant::now();
        if let Some(deadline) = app.next_deadline()
            && now >= deadline
        {
            let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
            let redraw = app.on_deadline(now, &mut cx);
            app_redraw = app_redraw.max(redraw);
            apply_update_cx(cx, &mut surfaces, &mut pending_actions, &mut running);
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

        if app_redraw != Redraw::None {
            for st in surfaces.values_mut() {
                match app_redraw {
                    Redraw::None => {}
                    Redraw::Paint => st.tree.mark_all_paint_dirty(),
                    Redraw::View => st.view_dirty = true,
                }
            }
        }

        // Apply pending surface open/close/invalidate requests from UpdateCx.
        process_surface_actions(
            &mut runtime,
            &mut surfaces,
            &mut pending_actions,
            options.scale,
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
                let node = app.view_surface(sid, &mut cx);
                st.reconcile(node);
            }
        }

        // 5. Render & commit only dirty surfaces whose previous frame completed.
        let now = Instant::now();
        for (&sid, st) in &mut surfaces {
            if !st.configured || st.frame_pending || !st.has_pending_work() {
                continue;
            }
            let frame = st.render(&mut text, &mut icons, now);
            if frame.glass_regions_changed {
                runtime.set_glass_regions(sid, st.glass_regions())?;
            }
            if !frame.damage.is_empty() {
                runtime.commit_damage(
                    sid,
                    frame.width,
                    frame.height,
                    st.argb,
                    st.pixels(),
                    &frame.damage,
                )?;
                st.frame_pending = true;
                if let Some(stats) = &options.stats {
                    stats.frames_committed.fetch_add(1, Ordering::Relaxed);
                }
            } else if frame.glass_regions_changed {
                runtime.commit_surface_only(sid)?;
            }
        }

        // 6. Compute earliest deadline (None when completely idle).
        let now = Instant::now();
        let mut deadline = app.next_deadline();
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
            let sources = app.sources();
            let mut extra_fds: Vec<BorrowedFd<'_>> = Vec::with_capacity(sources.len());
            for s in sources.iter() {
                extra_source_ids.push(s.id);
                extra_fds.push(s.fd);
            }
            last_wait = runtime.wait(&extra_fds, timeout)?;
        }
        if let Some(stats) = &options.stats {
            stats.poll_wakeups.fetch_add(1, Ordering::Relaxed);
        }
    }

    Ok(())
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
        let redraw = app.update(msg, &mut cx);
        if let Some(st) = surfaces.get_mut(&surface) {
            match redraw {
                Redraw::None => {}
                Redraw::Paint => st.tree.mark_all_paint_dirty(),
                Redraw::View => st.view_dirty = true,
            }
        }
        apply_update_cx(cx, surfaces, pending_actions, running);
    }
}

fn apply_update_cx<Msg>(
    cx: UpdateCx,
    surfaces: &mut BTreeMap<SurfaceId, SurfaceState<Msg>>,
    pending_actions: &mut Vec<SurfaceAction>,
    running: &mut bool,
) {
    if cx.quit {
        *running = false;
    }
    if let Some(policy) = cx.motion_policy {
        for st in surfaces.values_mut() {
            st.motion_policy = policy;
        }
    }
    if let Some(ts) = cx.text_scale {
        for st in surfaces.values_mut() {
            if st.theme.set_text_scale(ts) {
                st.tree.mark_all_layout_dirty();
            }
        }
    }
    if let Some(bold) = cx.bold_text {
        for st in surfaces.values_mut() {
            if st.theme.set_bold_text(bold) {
                st.tree.mark_all_layout_dirty();
            }
        }
    }
    if let Some(rt) = cx.reduce_transparency {
        for st in surfaces.values_mut() {
            if st.theme.set_reduce_transparency(rt) {
                st.tree.mark_all_paint_dirty();
            }
        }
    }
    pending_actions.extend(cx.actions);
}

fn process_surface_actions<Msg>(
    runtime: &mut WaylandRuntime,
    surfaces: &mut BTreeMap<SurfaceId, SurfaceState<Msg>>,
    pending_actions: &mut Vec<SurfaceAction>,
    scale: Scale,
) -> io::Result<()> {
    let tokens = runtime.tokens();
    for action in pending_actions.drain(..) {
        match action {
            SurfaceAction::Open(id, spec) => {
                if let std::collections::btree_map::Entry::Vacant(e) = surfaces.entry(id) {
                    runtime.create_surface(id, &spec)?;
                    let pw = scale.to_physical_u32(spec.initial_size.0 as f32).max(1);
                    let ph = scale.to_physical_u32(spec.initial_size.1 as f32).max(1);
                    let mut st = SurfaceState::new(id, pw, ph, scale, spec.argb);
                    st.apply_tokens(tokens);
                    if matches!(spec.role, SurfaceRoleSpec::Raw) {
                        st.configure(pw, ph, scale);
                    }
                    e.insert(st);
                }
            }
            SurfaceAction::Close(id) => {
                surfaces.remove(&id);
                runtime.destroy_surface(id)?;
            }
            SurfaceAction::Invalidate(id, redraw) => {
                if let Some(st) = surfaces.get_mut(&id) {
                    match redraw {
                        Redraw::None => {}
                        Redraw::Paint => st.tree.mark_all_paint_dirty(),
                        Redraw::View => st.view_dirty = true,
                    }
                }
            }
        }
    }
    Ok(())
}
