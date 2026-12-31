//! The event loop behind [`run_with_options`](crate::run_with_options):
//! one [`Runner`] owns the Wayland runtime, the app, and every surface, and
//! each turn drains events, runs what is due, renders what changed, and
//! blocks in `crystal_sys::poll::wait` until the next event or deadline.

use super::*;

/// What woke a turn, by how soon it wants an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Seen {
    Nothing,
    /// The pointer moved or scrolled, which it does far more often than the
    /// surface draws: more of it can wait for the next frame.
    Movement,
    /// One of the app's own sources, such as a program's output.
    Source,
    /// Anything else, such as a key.
    Other,
}

/// The state one run of an app keeps between turns.
pub(crate) struct Runner<A: App> {
    app: A,
    runtime: WaylandRuntime,
    text: TextEngine,
    icons: IconCache,
    stats: Option<Arc<RunStats>>,
    settings: Option<config::Settings>,
    config_watch: Option<crystal_config::ConfigWatcher>,
    look: Look,
    /// Files are being dragged over an app that takes files.
    file_hover: bool,
    active_scale: Scale,
    surfaces: BTreeMap<SurfaceId, SurfaceState<A::Msg>>,
    /// Surfaces the app draws itself (`SurfaceAction::OpenBuffer`).
    buffer_surfaces: BTreeSet<SurfaceId>,
    running: bool,
    last_wait: client::WaitResult,
    /// The ids of the app's sources in the last wait, in poll order.
    extra_source_ids: Vec<u32>,
    buffer_pointer: Point,
    buffer_long_press: Option<(SurfaceId, LongPress)>,
    modifiers: Modifiers,
    raw_modifiers: (u32, u32, u32, u32),
    keymap: Option<event::XkbInput>,
    key_repeat: KeyRepeat<SurfaceId>,
    text_input_key: Option<(widgets::FieldInput, SurfaceId)>,
    text_input_wanted: Option<client::TextInputState>,
    /// What this turn has seen besides timers.
    seen: Seen,
    /// What this turn's app callbacks asked to redraw everywhere.
    app_redraw: Redraw,
    /// Surface requests made during this turn.
    pending_actions: Vec<SurfaceAction>,
}

impl<A: App> Runner<A> {
    /// Connects, loads the fonts, and creates the initial surfaces.
    pub(crate) fn new(
        primary: Option<SurfaceSpec>,
        mut options: RunOptions,
        app: A,
    ) -> io::Result<Self> {
        // Surface buffers are large; give them back to the system when freed.
        let _ = crystal_sys::process::return_large_allocations();
        if options.stats.is_none() {
            let _ = crystal_sys::process::prefer_efficiency_cores();
        }
        let settings = options.config.take();
        let config_watch = settings
            .as_ref()
            .and_then(|settings| crystal_config::ConfigWatcher::new(&settings.path()).ok());
        let look = Look::of(settings.as_ref().map(config::Settings::current))
            .with_text_limits(options.text_scale_limits);
        look.apply_globals();
        let runtime = match (options.stream.take(), &options.wayland_socket) {
            (Some(stream), _) => WaylandRuntime::connect_stream(stream.try_clone()?)?,
            (None, Some(path)) => WaylandRuntime::connect_to_path(path)?,
            (None, None) => WaylandRuntime::connect_default()?,
        };
        let text = match &options.font_override {
            Some(bytes) => {
                TextEngine::from_font(crystal_renderer::SoftwareFont::from_bytes(bytes.clone())?)
            }
            None if options.ui_font_only => {
                TextEngine::from_font(crystal_renderer::SoftwareFont::open_default_ui()?)
            }
            None => TextEngine::open_default()?,
        };
        let mut runner = Self {
            app,
            runtime,
            text,
            icons: IconCache::new(),
            stats: options.stats,
            settings,
            config_watch,
            look,
            file_hover: false,
            active_scale: options.scale,
            surfaces: BTreeMap::new(),
            buffer_surfaces: BTreeSet::new(),
            running: true,
            last_wait: client::WaitResult::default(),
            extra_source_ids: Vec::new(),
            buffer_pointer: Point::ZERO,
            buffer_long_press: None,
            modifiers: Modifiers::default(),
            raw_modifiers: (0, 0, 0, 0),
            keymap: None,
            key_repeat: KeyRepeat::new(),
            text_input_key: None,
            text_input_wanted: None,
            seen: Seen::Nothing,
            app_redraw: Redraw::None,
            pending_actions: Vec::new(),
        };
        let mut initial = Vec::new();
        if let Some(primary) = primary {
            initial.push((SurfaceId::PRIMARY, primary));
        }
        initial.extend(options.extra_surfaces);
        runner.create_initial_surfaces(initial)?;
        Ok(runner)
    }

    fn create_initial_surfaces(&mut self, list: Vec<(SurfaceId, SurfaceSpec)>) -> io::Result<()> {
        let initial_tokens = self.runtime.tokens();
        let initial_breakpoint = self.runtime.compact().map(breakpoint_from_compact);
        let scale = self.active_scale;
        for (id, spec) in list {
            self.runtime.create_surface(id, &spec)?;
            self.runtime
                .set_surface_logical_size(id, spec.initial_size.0, spec.initial_size.1);
            let phys_w = scale.to_physical_u32(spec.initial_size.0 as f32).max(1);
            let phys_h = scale.to_physical_u32(spec.initial_size.1 as f32).max(1);
            // Every runtime surface paints straight into its released SHM buffer:
            // no retained heap copy, and one buffer where the compositor copies
            // on commit (see `WaylandRuntime::paint_shm`).
            let mut st = SurfaceState::new_surface(id, phys_w, phys_h, scale, spec.argb, true);
            st.logical_size = (spec.initial_size.0.max(1), spec.initial_size.1.max(1));
            st.apply_tokens(initial_tokens);
            self.look.apply(&mut st);
            st.set_output_breakpoint(initial_breakpoint);
            if matches!(
                spec.role,
                SurfaceRoleSpec::Raw | SurfaceRoleSpec::Shell { .. } | SurfaceRoleSpec::InputPopup
            ) {
                st.configure(phys_w, phys_h, scale);
            }
            self.surfaces.insert(id, st);
        }
        Ok(())
    }

    /// Runs until the app quits or the compositor goes away.
    pub(crate) fn run(mut self) -> io::Result<()> {
        self.start()?;
        while self.running {
            self.turn()?;
        }
        Ok(())
    }

    /// [`App::init`], then the first [`App::on_config`].
    fn start(&mut self) -> io::Result<()> {
        let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
        let redraw = self.app.init(&mut cx);
        self.finish(cx);
        mark_all(&mut self.surfaces, redraw);
        if let Some(settings) = &mut self.settings {
            settings.take_change();
            let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
            let redraw = self.app.on_config(settings, &mut cx);
            self.finish(cx);
            mark_all(&mut self.surfaces, redraw);
        }
        self.process_surface_actions()
    }

    /// One pass of the loop, ending in the wait for what comes next.
    fn turn(&mut self) -> io::Result<()> {
        self.seen = Seen::Nothing;
        self.app_redraw = Redraw::None;
        self.pending_actions = Vec::new();

        // 1. Drain all buffered Wayland events.
        self.drain_events()?;
        if !self.running {
            let _ = self.process_surface_actions();
            return Ok(());
        }
        self.deliver_clipboard()?;
        self.deliver_drop()?;

        // 2. Reload a changed configuration, then dispatch ready
        //    App::sources() (they follow the watcher in the poll set).
        self.dispatch_ready_sources();

        // 3. Dispatch expired deadlines (app, long-press, scrollbar, animations).
        let now = Instant::now();
        self.dispatch_deadlines(now);
        self.apply_config_change();
        self.tick_surfaces(now);
        mark_all(&mut self.surfaces, self.app_redraw);

        // Apply pending surface open/close/invalidate requests from UpdateCx.
        self.process_surface_actions()?;
        if !self.running {
            return Ok(());
        }

        // 4. Rebuild `view()` for any dirty surface, then fit content-sized
        //    shell surfaces and place them.
        self.rebuild_views();
        self.fit_shell_surfaces()?;

        // 5. Render & commit only dirty surfaces whose previous frame completed.
        self.render_surfaces()?;
        self.sync_text_input()?;

        // 6.–7. Block until the next real event or deadline.
        let timeout = self.next_timeout();
        let rest = self.rest();
        let timeout = rest.map_or(timeout, |rest| {
            Some(timeout.map_or(rest, |timeout| timeout.min(rest)))
        });
        self.wait(timeout, rest.is_none())
    }

    // --- Shared plumbing -------------------------------------------------

    /// Takes what an app callback asked for (surface actions, quitting).
    fn finish(&mut self, cx: UpdateCx) {
        apply_update_cx(cx, &mut self.pending_actions, &mut self.running);
    }

    fn redraw_app(&mut self, redraw: Redraw) {
        self.app_redraw = self.app_redraw.max(redraw);
    }

    fn mark(&mut self, surface: SurfaceId, redraw: Redraw) {
        if let Some(st) = self.surfaces.get_mut(&surface) {
            mark_one(st, redraw);
        }
    }

    fn dispatch(&mut self, surface: SurfaceId, msgs: Vec<A::Msg>) {
        dispatch_messages(
            &mut self.app,
            surface,
            msgs,
            &mut self.surfaces,
            &mut self.pending_actions,
            &mut self.running,
        );
    }

    fn dispatch_key(&mut self, surface: SurfaceId, event: KeyEvent) {
        dispatch_key(
            &mut self.app,
            surface,
            event,
            &mut self.surfaces,
            &mut self.pending_actions,
            &mut self.running,
        );
    }

    /// Delivers the key events a raw key produces (through the keymap).
    fn dispatch_raw_key(&mut self, surface: SurfaceId, key: u32, pressed: bool) {
        let events = match &mut self.keymap {
            Some(xkb) => xkb.translate(key, pressed, self.modifiers),
            None => vec![KeyEvent::new(key, pressed, self.modifiers)],
        };
        for key_event in events {
            self.dispatch_key(surface, key_event);
        }
    }

    fn process_surface_actions(&mut self) -> io::Result<()> {
        process_surface_actions(
            &mut self.runtime,
            &mut self.surfaces,
            &mut self.buffer_surfaces,
            &mut self.pending_actions,
            self.active_scale,
            &mut self.text,
            self.look,
        )
    }

    /// An update context for drag and drop on `surface`.
    fn drag_cx(&self, surface: SurfaceId, point: Option<Point>) -> UpdateCx {
        let mut cx = UpdateCx::new(surface);
        cx.pointer = point;
        cx.modifiers = self.modifiers;
        cx.breakpoint = self.surfaces.get(&surface).map(|st| st.breakpoint());
        if let (Some(point), Some(st)) = (point, self.surfaces.get(&surface)) {
            cx.drag_path = st.tree.path_at(point);
        }
        cx
    }

    // --- 1. Wayland events -----------------------------------------------

    fn drain_events(&mut self) -> io::Result<()> {
        loop {
            let ev = match self.runtime.poll_event() {
                Ok(Some(ev)) => ev,
                Ok(None) => return Ok(()),
                Err(err) if is_disconnect(&err) => {
                    self.running = false;
                    return Ok(());
                }
                Err(err) => return Err(err),
            };
            self.handle_event(ev)?;
        }
    }

    fn handle_event(&mut self, ev: RuntimeEvent) -> io::Result<()> {
        self.seen = self.seen.max(match &ev {
            RuntimeEvent::BufferReleased { .. } | RuntimeEvent::Frame { .. } => Seen::Nothing,
            RuntimeEvent::PointerMotion { .. } | RuntimeEvent::PointerAxis { .. } => Seen::Movement,
            _ => Seen::Other,
        });
        match ev {
            // Widget surfaces draw on the CPU into SHM; only apps
            // driving a `gpu::GpuSurface` share GPU buffers.
            RuntimeEvent::BufferReleased { .. } => {}
            RuntimeEvent::Configure {
                surface,
                width,
                height,
            } => self.on_configure(surface, width, height),
            RuntimeEvent::Scale { surface, scale } => self.on_scale(surface, scale),
            RuntimeEvent::Theme { surface, tokens } => self.on_theme(surface, tokens),
            RuntimeEvent::Layout { compact } => self.on_layout(compact),
            RuntimeEvent::Close { surface } | RuntimeEvent::PopupDone { surface } => {
                let mut cx = UpdateCx::new(surface);
                self.app.on_surface_close(surface, &mut cx);
                self.finish(cx);
            }
            RuntimeEvent::Frame { surface } => self.on_frame(surface),
            RuntimeEvent::PointerEnter { .. }
            | RuntimeEvent::PointerLeave { .. }
            | RuntimeEvent::PointerMotion { .. }
            | RuntimeEvent::PointerButton { .. }
            | RuntimeEvent::PointerAxis { .. } => self.on_pointer(ev),
            RuntimeEvent::KeyboardEnter { .. }
            | RuntimeEvent::KeyboardLeave { .. }
            | RuntimeEvent::Modifiers { .. }
            | RuntimeEvent::RepeatInfo { .. }
            | RuntimeEvent::Keymap(_)
            | RuntimeEvent::Key { .. } => self.on_keyboard(ev),
            RuntimeEvent::TextInput {
                delete,
                commit,
                preedit,
            } => {
                if let Some(surface) = self.runtime.text_input_surface() {
                    apply_text_input(
                        &mut self.app,
                        surface,
                        delete,
                        commit,
                        preedit,
                        &mut self.surfaces,
                        &mut self.pending_actions,
                        &mut self.running,
                    );
                }
            }
            RuntimeEvent::A11ySubscribe { .. }
            | RuntimeEvent::A11ySnapshotRequest { .. }
            | RuntimeEvent::A11yPerform { .. } => self.on_a11y(ev)?,
            RuntimeEvent::Protocol { opcode, body } => {
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                let redraw = self.app.on_protocol(opcode, &body, &mut cx);
                self.redraw_app(redraw);
                self.finish(cx);
            }
            RuntimeEvent::Outputs(outputs) => {
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                let redraw = self.app.on_outputs(&outputs, &mut cx);
                self.redraw_app(redraw);
                self.finish(cx);
            }
            RuntimeEvent::InputMethod(event) => {
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                let redraw = self.app.on_input_method(event, &mut cx);
                self.redraw_app(redraw);
                self.finish(cx);
            }
            RuntimeEvent::DragEnter { .. }
            | RuntimeEvent::DragMotion { .. }
            | RuntimeEvent::DragLeave { .. }
            | RuntimeEvent::DragFinished { .. } => self.on_drag(ev),
        }
        Ok(())
    }

    fn on_configure(&mut self, surface: SurfaceId, width: u32, height: u32) {
        let Some(st) = self.surfaces.get_mut(&surface) else {
            return;
        };
        st.logical_size = (width.max(1), height.max(1));
        let phys_w = st.scale.to_physical_u32(width as f32).max(1);
        let phys_h = st.scale.to_physical_u32(height as f32).max(1);
        self.runtime
            .set_surface_logical_size(surface, width, height);
        st.configure(phys_w, phys_h, st.scale);
        let viewport = st.viewport_logical();
        let scale = st.scale;
        let breakpoint = st.breakpoint();
        let mut cx = UpdateCx::new(surface);
        cx.breakpoint = Some(breakpoint);
        if surface == SurfaceId::PRIMARY {
            self.app.on_breakpoint(breakpoint, &mut cx);
        }
        let redraw = self
            .app
            .on_configure(surface, viewport, scale, &self.text, &mut cx);
        self.mark(surface, redraw);
        self.finish(cx);
    }

    fn on_scale(&mut self, surface: SurfaceId, scale: Scale) {
        self.active_scale = scale;
        if let Some(st) = self.surfaces.get_mut(&surface) {
            if st.scale == scale {
                return;
            }
            let (lw, lh) = st.logical_size;
            let phys_w = scale.to_physical_u32(lw as f32).max(1);
            let phys_h = scale.to_physical_u32(lh as f32).max(1);
            self.runtime.set_surface_logical_size(surface, lw, lh);
            self.runtime.resize_surface(surface, phys_w, phys_h);
            st.configure(phys_w, phys_h, scale);
            let viewport = st.viewport_logical();
            let mut cx = UpdateCx::new(surface);
            cx.breakpoint = Some(st.breakpoint());
            let redraw = self
                .app
                .on_configure(surface, viewport, scale, &self.text, &mut cx);
            if let Some(st) = self.surfaces.get_mut(&surface) {
                mark_one(st, redraw);
                st.view_dirty = true;
            }
            self.finish(cx);
        } else if self.buffer_surfaces.contains(&surface) {
            let mut cx = UpdateCx::new(surface);
            let _ = self
                .app
                .on_configure(surface, Size::ZERO, scale, &self.text, &mut cx);
            self.finish(cx);
        }
    }

    fn on_theme(&mut self, surface: Option<SurfaceId>, tokens: Tokens) {
        match surface {
            None => {
                for st in self.surfaces.values_mut() {
                    st.apply_tokens(tokens);
                }
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                self.app.on_theme(&tokens, &mut cx);
                self.finish(cx);
            }
            Some(sid) => {
                if let Some(st) = self.surfaces.get_mut(&sid) {
                    st.apply_tokens(tokens);
                }
            }
        }
    }

    fn on_layout(&mut self, compact: bool) {
        let bp = breakpoint_from_compact(compact);
        for st in self.surfaces.values_mut() {
            st.set_output_breakpoint(Some(bp));
        }
        let primary_bp = self
            .surfaces
            .get(&SurfaceId::PRIMARY)
            .map(|st| st.breakpoint())
            .unwrap_or(bp);
        let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
        cx.breakpoint = Some(primary_bp);
        self.app.on_breakpoint(primary_bp, &mut cx);
        self.finish(cx);
    }

    fn on_frame(&mut self, surface: SurfaceId) {
        if let Some(st) = self.surfaces.get_mut(&surface) {
            st.frame_pending = false;
        }
        let mut cx = UpdateCx::new(surface);
        let redraw = self.app.on_frame_shown(surface, &mut cx);
        self.mark(surface, redraw);
        self.finish(cx);
    }

    /// Pointer events: surfaces the app draws itself get presses and long
    /// presses; widget surfaces route through their input state.
    fn on_pointer(&mut self, ev: RuntimeEvent) {
        match ev {
            RuntimeEvent::PointerEnter { surface, x, y }
            | RuntimeEvent::PointerMotion { surface, x, y }
                if self.buffer_surfaces.contains(&surface) =>
            {
                self.buffer_pointer = Point::new(x as f32, y as f32);
                if self
                    .buffer_long_press
                    .is_some_and(|(_, press)| press.moved(self.buffer_pointer))
                {
                    self.buffer_long_press = None;
                }
            }
            RuntimeEvent::PointerLeave { surface } if self.buffer_surfaces.contains(&surface) => {
                self.buffer_long_press = None;
            }
            RuntimeEvent::PointerButton {
                surface,
                button,
                pressed,
            } if self.buffer_surfaces.contains(&surface) => {
                self.on_buffer_button(surface, button, pressed);
            }
            RuntimeEvent::PointerEnter { surface, x, y } => {
                let msgs = if let Some(st) = self.surfaces.get_mut(&surface) {
                    let p = Point::new(x as f32, y as f32);
                    st.input.pointer_enter(&mut st.tree, p)
                } else {
                    Vec::new()
                };
                self.dispatch(surface, msgs);
            }
            RuntimeEvent::PointerLeave { surface } => {
                let msgs = match self.surfaces.get_mut(&surface) {
                    Some(st) => st.input.pointer_leave(&mut st.tree),
                    None => Vec::new(),
                };
                self.dispatch(surface, msgs);
            }
            RuntimeEvent::PointerMotion { surface, x, y } => {
                let msgs = if let Some(st) = self.surfaces.get_mut(&surface) {
                    let p = Point::new(x as f32, y as f32);
                    st.input.pointer_motion(&mut st.tree, p)
                } else {
                    Vec::new()
                };
                self.dispatch(surface, msgs);
            }
            RuntimeEvent::PointerButton {
                surface,
                button,
                pressed,
            } => {
                let now = Instant::now();
                let msgs = if let Some(st) = self.surfaces.get_mut(&surface) {
                    st.input.pointer_button(
                        &mut st.tree,
                        PointerButton::from_raw(button),
                        pressed,
                        now,
                    )
                } else {
                    Vec::new()
                };
                self.dispatch(surface, msgs);
            }
            RuntimeEvent::PointerAxis {
                surface,
                axis,
                value,
            } => {
                let msgs = self.scroll_messages(surface, axis, value);
                self.dispatch(surface, msgs);
            }
            _ => {}
        }
    }

    fn on_buffer_button(&mut self, surface: SurfaceId, button: u32, pressed: bool) {
        let button = PointerButton::from_raw(button);
        if button == PointerButton::Left {
            self.buffer_long_press = (pressed && self.app.buffer_has_long_press(surface))
                .then(|| (surface, LongPress::new(self.buffer_pointer, Instant::now())));
        }
        if pressed {
            let mut cx = UpdateCx::new(surface);
            let redraw = self.app.on_buffer_press(
                surface,
                button,
                self.buffer_pointer.x,
                self.buffer_pointer.y,
                &mut cx,
            );
            self.redraw_app(redraw);
            self.finish(cx);
        }
    }

    /// A wheel or touchpad scroll: the hovered widget's own message, or the
    /// scroll view under the pointer moving (and saying where it went).
    fn scroll_messages(&mut self, surface: SurfaceId, axis: u32, value: f64) -> Vec<A::Msg> {
        let now = Instant::now();
        let mut msgs = Vec::new();
        if let Some(st) = self.surfaces.get_mut(&surface) {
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
                    if st
                        .input
                        .pointer_axis(&mut st.tree, ax, value as f32, now, st.motion_policy)
                        && let Some(target) = target
                    {
                        msgs.extend(st.tree.scroll_position_msg(target));
                    }
                }
            }
        }
        msgs
    }

    fn on_keyboard(&mut self, ev: RuntimeEvent) {
        match ev {
            RuntimeEvent::KeyboardEnter { surface } | RuntimeEvent::KeyboardLeave { surface } => {
                let focused = matches!(ev, RuntimeEvent::KeyboardEnter { .. });
                self.key_repeat.cancel();
                if !focused && let Some(xkb) = &mut self.keymap {
                    xkb.reset_compose();
                }
                let mut cx = UpdateCx::new(surface);
                let redraw = self.app.on_keyboard_focus(focused, &mut cx);
                self.mark(surface, redraw);
                self.finish(cx);
            }
            RuntimeEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                self.raw_modifiers = (depressed, latched, locked, group);
                self.modifiers = Modifiers::from_wayland_full(depressed, latched, locked, group);
                if let Some(xkb) = &mut self.keymap {
                    xkb.update_modifiers(depressed, latched, locked, group);
                }
                for st in self.surfaces.values_mut() {
                    st.input.set_modifiers(self.modifiers);
                }
            }
            RuntimeEvent::RepeatInfo { rate, delay } => self.key_repeat.set_info(rate, delay),
            RuntimeEvent::Keymap(text) => {
                let mut xkb = event::XkbInput::from_xkb_text(&text);
                let (depressed, latched, locked, group) = self.raw_modifiers;
                xkb.update_modifiers(depressed, latched, locked, group);
                self.keymap = Some(xkb);
            }
            RuntimeEvent::Key {
                surface,
                key,
                pressed,
            } => {
                self.key_repeat.key(surface, key, pressed, Instant::now());
                self.dispatch_raw_key(surface, key, pressed);
            }
            _ => {}
        }
    }

    fn on_a11y(&mut self, ev: RuntimeEvent) -> io::Result<()> {
        match ev {
            RuntimeEvent::A11ySubscribe { surface, on } => {
                if let Some(st) = self.surfaces.get_mut(&surface) {
                    st.a11y_reported = on.then(|| st.tree.semantic_revision());
                }
            }
            RuntimeEvent::A11ySnapshotRequest { serial, surface } => {
                // Built only now, sent once, and dropped.
                let bytes = match self.surfaces.get(&surface) {
                    Some(st) => a11y::encode(&st.tree),
                    None => a11y::encode_empty(),
                };
                if let Some(stats) = &self.stats {
                    stats.a11y_snapshots.fetch_add(1, Ordering::Relaxed);
                }
                match self.runtime.a11y_snapshot(serial, &bytes) {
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
                let outcome = match (surface.and_then(|sid| self.surfaces.get(&sid)), action) {
                    (Some(st), Some(action)) => {
                        let value = (action == a11y::Action::SetValue).then_some(value.as_str());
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
                self.runtime.a11y_performed(serial, code)?;
                if let (Ok((action, msg)), Some(surface)) = (outcome, surface) {
                    if action == a11y::Action::SetValue && msg.is_none() {
                        // The field with the keyboard: everything around the
                        // caret goes, then the value is typed, as the input
                        // method's text would be (a secret field too: it is
                        // written, never read back).
                        apply_text_input(
                            &mut self.app,
                            surface,
                            (u32::MAX, u32::MAX),
                            Some(value),
                            None,
                            &mut self.surfaces,
                            &mut self.pending_actions,
                            &mut self.running,
                        );
                        return Ok(());
                    }
                    if action == a11y::Action::Focus
                        && let Some(st) = self.surfaces.get_mut(&surface)
                    {
                        st.input
                            .set_focused(&mut st.tree, Some(tree::WidgetId(node)), true);
                    }
                    // The node's own message, through the same path
                    // as a real click.
                    self.dispatch(surface, msg.into_iter().collect());
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Drag and drop over a surface. An app that takes files gets only the
    /// drop outline (and [`App::on_files`] on the drop); others get every
    /// step.
    fn on_drag(&mut self, ev: RuntimeEvent) {
        match ev {
            RuntimeEvent::DragEnter {
                surface,
                x,
                y,
                mime_types,
                source_actions,
            } => {
                let point = Point::new(x as f32, y as f32);
                let mut cx = self.drag_cx(surface, Some(point));
                let redraw = if self.app.accepts_files() {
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
                    set_file_hover(&mut self.file_hover, files, &mut self.surfaces);
                    Redraw::None
                } else {
                    self.app
                        .on_drag_enter(surface, point, &mime_types, source_actions, &mut cx)
                };
                self.mark(surface, redraw);
                self.finish(cx);
            }
            RuntimeEvent::DragMotion { surface, x, y } => {
                let point = Point::new(x as f32, y as f32);
                let mut cx = self.drag_cx(surface, Some(point));
                let redraw = if self.app.accepts_files() {
                    Redraw::None
                } else {
                    self.app.on_drag_motion(surface, point, &mut cx)
                };
                self.mark(surface, redraw);
                self.finish(cx);
            }
            RuntimeEvent::DragLeave { surface } => {
                let mut cx = self.drag_cx(surface, None);
                let redraw = if self.app.accepts_files() {
                    set_file_hover(&mut self.file_hover, false, &mut self.surfaces);
                    Redraw::None
                } else {
                    self.app.on_drag_leave(surface, &mut cx)
                };
                self.mark(surface, redraw);
                self.finish(cx);
            }
            RuntimeEvent::DragFinished { cancelled, action } => {
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                cx.modifiers = self.modifiers;
                let redraw = self.app.on_drag_finished(cancelled, action, &mut cx);
                self.redraw_app(redraw);
                self.finish(cx);
            }
            _ => {}
        }
    }

    /// A finished clipboard read. An old paste is not delivered if input
    /// requested a different one or removed its editor this turn (the
    /// queued action drops the old read descriptor).
    fn deliver_clipboard(&mut self) -> io::Result<()> {
        if self.pending_actions.iter().any(|action| {
            matches!(
                action,
                SurfaceAction::RequestClipboard | SurfaceAction::CancelClipboard
            )
        }) {
            return Ok(());
        }
        match self.runtime.take_clipboard_text() {
            Ok(Some(clip_text)) => {
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                let redraw = self.app.on_clipboard(clip_text, &mut cx);
                self.redraw_app(redraw);
                self.finish(cx);
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// A finished drop's data.
    fn deliver_drop(&mut self) -> io::Result<()> {
        let drop_payload = match self.runtime.take_drop_data() {
            Ok(Some(drop_payload)) => drop_payload,
            Ok(None) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => return Ok(()),
            Err(error) => return Err(error),
        };
        let point = Point::new(drop_payload.x as f32, drop_payload.y as f32);
        let paths = if drop_payload.mime == dnd::MIME_URI_LIST {
            dnd::decode_uri_list(&drop_payload.bytes)
        } else {
            Vec::new()
        };
        let mut cx = self.drag_cx(drop_payload.surface, Some(point));
        let redraw = if self.app.accepts_files() {
            set_file_hover(&mut self.file_hover, false, &mut self.surfaces);
            if paths.is_empty() {
                Redraw::None
            } else {
                self.app.on_files(paths, &mut cx)
            }
        } else {
            self.app.on_drop(
                drop_payload.surface,
                point,
                drop_payload.action,
                paths,
                &mut cx,
            )
        };
        self.mark(drop_payload.surface, redraw);
        self.finish(cx);
        Ok(())
    }

    // --- 2. Configuration file and app sources ---------------------------

    fn dispatch_ready_sources(&mut self) {
        let first_app_source = usize::from(self.config_watch.is_some());
        if first_app_source == 1 && self.last_wait.is_extra_ready(0) {
            self.reload_config();
        }
        for i in 0..self.extra_source_ids.len() {
            if self.last_wait.is_extra_ready(first_app_source + i) {
                self.seen = self.seen.max(Seen::Source);
                let source_id = self.extra_source_ids[i];
                let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                let redraw = self.app.on_source(source_id, &mut cx);
                self.redraw_app(redraw);
                self.finish(cx);
            }
        }
    }

    /// The configuration watch fired: reload, or tell the app the file is
    /// broken (the last valid configuration stays).
    fn reload_config(&mut self) {
        let (Some(watch), Some(settings)) = (&mut self.config_watch, &mut self.settings) else {
            return;
        };
        match watch.changed() {
            Ok(true) => {
                if let Err(error) = settings.reload() {
                    let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
                    let redraw = self.app.on_config_error(&error, &mut cx);
                    self.redraw_app(redraw);
                    self.finish(cx);
                }
            }
            Ok(false) => {}
            Err(error) => {
                // A watch that cannot be read would wake the loop forever.
                eprintln!("crystal-ui: configuration watch failed: {error}");
                self.config_watch = None;
            }
        }
    }

    /// A configuration read from disk or saved by the app this turn.
    fn apply_config_change(&mut self) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        if !settings.take_change() {
            return;
        }
        let next = Look::of(Some(settings.current())).with_text_limits(self.look.text_limits);
        if next != self.look {
            self.look = next;
            self.look.apply_globals();
            for st in self.surfaces.values_mut() {
                self.look.apply(st);
            }
        }
        let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
        let redraw = self.app.on_config(settings, &mut cx);
        self.redraw_app(redraw);
        self.finish(cx);
    }

    // --- 3. Deadlines ----------------------------------------------------

    /// The app's deadline, key repeat, a long press on a buffer surface,
    /// and the focused field's caret blink.
    fn dispatch_deadlines(&mut self, now: Instant) {
        if let Some(deadline) = self.app.next_deadline()
            && now >= deadline
        {
            let mut cx = UpdateCx::new(SurfaceId::PRIMARY);
            cx.frame_unseen = self
                .surfaces
                .get(&SurfaceId::PRIMARY)
                .is_some_and(|st| st.frame_pending);
            let redraw = self.app.on_deadline(now, &mut cx);
            self.redraw_app(redraw);
            self.finish(cx);
        }

        if let Some((surface, key)) = self.key_repeat.due(now) {
            if self.surfaces.contains_key(&surface) {
                self.dispatch_raw_key(surface, key, true);
            } else {
                self.key_repeat.cancel();
            }
        }

        if let Some((surface, press)) = self.buffer_long_press
            && now >= press.deadline
        {
            self.buffer_long_press = None;
            if self.buffer_surfaces.contains(&surface) {
                let mut cx = UpdateCx::new(surface);
                let redraw = self
                    .app
                    .on_buffer_long_press(surface, press.origin, &mut cx);
                self.redraw_app(redraw);
                self.finish(cx);
            }
        }

        // The focused field's caret blinks without the app. Only the
        // surface the text input entered is redrawn, when it is known.
        if let Some(field) = widgets::input_field()
            && field.deadline().is_some_and(|due| now >= due)
        {
            let redraw = field.tick(now);
            match self
                .runtime
                .text_input_surface()
                .and_then(|sid| self.surfaces.get_mut(&sid))
            {
                Some(st) => mark_one(st, redraw),
                None => self.redraw_app(redraw),
            }
        }
    }

    /// Scrollbar fades, animations, and long presses on every surface.
    fn tick_surfaces(&mut self, now: Instant) {
        let surface_ids: Vec<SurfaceId> = self.surfaces.keys().copied().collect();
        for sid in surface_ids {
            let lp_msgs = if let Some(st) = self.surfaces.get_mut(&sid) {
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
            self.dispatch(sid, lp_msgs);
        }
    }

    // --- 4. Views and layout ---------------------------------------------

    fn rebuild_views(&mut self) {
        let _scale = SurfaceTextScale::save();
        let now = Instant::now();
        for (&sid, st) in &mut self.surfaces {
            // A key may be meant for what the new view adds, so only then is
            // it built before it can be drawn.
            let early = self.seen == Seen::Other;
            if st.configured && st.view_dirty && (early || st.frame_wait(now).is_none()) {
                SurfaceTextScale::enter(&st.theme);
                let mut cx = ViewCx {
                    surface: sid,
                    theme: &st.theme,
                    viewport: st.viewport_logical(),
                    scale: st.scale,
                    breakpoint: st.breakpoint(),
                    motion_policy: st.motion_policy,
                    _marker: PhantomData,
                };
                let mut node = self.app.view_surface(sid, &mut cx);
                if sid == SurfaceId::PRIMARY && self.app.accepts_files() {
                    node = drop_frame(node, self.file_hover);
                }
                st.reconcile(node);
            }
        }
    }

    /// Sizes content-fitted shell surfaces to their view and places them.
    fn fit_shell_surfaces(&mut self) -> io::Result<()> {
        let _scale = SurfaceTextScale::save();
        for (&sid, st) in &mut self.surfaces {
            let Some(fit) = st.fit else {
                continue;
            };
            if !st.configured || !(st.fit_dirty || st.tree.has_layout_dirty()) {
                continue;
            }
            SurfaceTextScale::enter(&st.theme);
            st.fit_dirty = false;
            let bp = st.breakpoint();
            let width = st.viewport_logical().width;
            let size = natural_size(&mut st.tree, width, st.scale, bp, &self.text, &st.theme);
            let height_px = st.scale.to_physical_ceil_u32(size.height).max(1);
            let height = st.scale.to_logical_f32(height_px as f32).round().max(1.0) as i32;
            if height_px != st.viewport_px.1 {
                let width_px = st.viewport_px.0;
                st.logical_size.1 = height as u32;
                self.runtime
                    .set_surface_logical_size(sid, st.logical_size.0, st.logical_size.1);
                self.runtime.resize_surface(sid, width_px, height_px);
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
                self.runtime.set_shell_position(sid, fit.x, y)?;
            }
        }
        Ok(())
    }

    // --- 5. Rendering ----------------------------------------------------

    fn render_surfaces(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let _scale = SurfaceTextScale::save();
        for (&sid, st) in &mut self.surfaces {
            if !st.configured
                || st.frame_pending
                || !st.has_pending_work()
                || st.frame_wait(now).is_some()
            {
                continue;
            }
            SurfaceTextScale::enter(&st.theme);
            // Runner surfaces always paint into their shared memory.
            let (text, icons) = (&mut self.text, &mut self.icons);
            let Some((slot, frame)) =
                self.runtime
                    .paint_shm(sid, st.viewport_px, st.argb, |pixels, stale, zeroed| {
                        st.render_into(text, icons, now, pixels, stale, zeroed)
                    })?
            else {
                continue;
            };
            if frame.glass_regions_changed {
                self.runtime.set_glass_regions(sid, st.glass_regions())?;
            }
            // A window private as a whole says so before its first commit,
            // so the agent never lists it (L2).
            if !st.a11y_private_sent && a11y::root_private(&st.tree) {
                st.a11y_private_sent = true;
                self.runtime.a11y_set_private(sid)?;
            }
            if !frame.damage.is_empty() {
                self.runtime
                    .present_shm(sid, slot, &frame.damage, frame.scrolled)?;
                st.frame_pending = true;
                st.next_frame = Some(now + anim::frame_interval());
                if let Some(stats) = &self.stats {
                    stats.frames_committed.fetch_add(1, Ordering::Relaxed);
                }
                // At most one `changed` per committed frame, and only when
                // the frame changed what a reader sees.
                if let Some(reported) = st.a11y_reported.as_mut() {
                    let revision = st.tree.semantic_revision();
                    if *reported != revision {
                        *reported = revision;
                        self.runtime.a11y_changed(sid)?;
                        if let Some(stats) = &self.stats {
                            stats.a11y_changes.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            } else if frame.glass_regions_changed {
                self.runtime.commit_surface_only(sid)?;
            }
        }
        Ok(())
    }

    /// The focused text field's state for the input method, rebuilt only
    /// when its text, caret, or place changed.
    fn sync_text_input(&mut self) -> io::Result<()> {
        let field = widgets::input_field();
        let field_key = field
            .as_ref()
            .zip(self.runtime.text_input_surface())
            .map(|(field, surface)| (field.input_state(), surface));
        if field_key != self.text_input_key {
            self.text_input_key = field_key;
            self.text_input_wanted = field
                .zip(field_key)
                .map(|(field, (input, surface))| text_input_state(&field, input, surface));
        }
        let wanted = self.text_input_wanted.clone().or_else(|| {
            let surface = self.runtime.text_input_surface()?;
            self.app
                .text_entry(surface)
                .map(|entry| entry_input_state(&entry, surface))
        });
        self.runtime.sync_text_input(wanted)
    }

    // --- 6.–7. Waiting ---------------------------------------------------

    /// How long to wait: until the earliest deadline, or `None` when
    /// completely idle.
    fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut deadline = self.app.next_deadline();
        if let Some(blink) = widgets::input_field().and_then(|field| field.deadline()) {
            deadline = Some(deadline.map_or(blink, |d| d.min(blink)));
        }
        if let Some((_, press)) = self.buffer_long_press {
            deadline = Some(deadline.map_or(press.deadline, |d| d.min(press.deadline)));
        }
        if let Some(next) = self.key_repeat.deadline() {
            deadline = Some(deadline.map_or(next, |d| d.min(next)));
        }
        for st in self.surfaces.values() {
            if let Some(lp) = st.input.next_deadline() {
                deadline = Some(deadline.map_or(lp, |d| d.min(lp)));
            }
            if !st.frame_pending {
                // Nothing moves on screen before the next frame may be drawn.
                let next_frame = st.frame_wait(now);
                let shown = |at: Instant| next_frame.map_or(at, |next| at.max(next));
                if let Some(next) = next_frame.filter(|_| st.configured && st.has_pending_work()) {
                    deadline = Some(deadline.map_or(next, |d| d.min(next)));
                }
                if let Some(anim) = st.animator.next_deadline(now, st.motion_policy).map(shown) {
                    deadline = Some(deadline.map_or(anim, |d| d.min(anim)));
                }
                if let Some(sb) = st
                    .tree
                    .next_scrollbar_deadline(now, st.motion_policy)
                    .map(shown)
                {
                    deadline = Some(deadline.map_or(sb, |d| d.min(sb)));
                }
            }
        }
        deadline.map(|d| d.saturating_duration_since(now))
    }

    /// How long to leave the compositor's events unread. A pointer reports
    /// its movement several times per frame drawn, so after a turn that saw
    /// only movement the rest is taken together, once per frame.
    fn rest(&self) -> Option<Duration> {
        if self.seen != Seen::Movement {
            return None;
        }
        let now = Instant::now();
        let next = self
            .surfaces
            .values()
            .filter_map(|st| st.frame_wait(now))
            .min();
        Some(next.map_or(anim::frame_interval(), |at| at - now))
    }

    /// Blocks in `crystal_sys::poll::wait` until the next real event (of the
    /// compositor's only if `events`) or
    /// `timeout`: the Wayland socket, the configuration watch, then the
    /// app's sources.
    fn wait(&mut self, timeout: Option<Duration>, events: bool) -> io::Result<()> {
        self.extra_source_ids.clear();
        {
            let app_sources = self.app.sources();
            self.extra_source_ids
                .extend(app_sources.iter().map(|source| source.id));
            self.last_wait = match &self.config_watch {
                Some(watch) => {
                    let mut sources = SourceSet::single(Source::new(
                        u32::MAX,
                        crystal_sys::fd::AsFd::as_fd(watch),
                    ));
                    for source in app_sources.iter() {
                        sources.push(*source);
                    }
                    self.runtime.wait_for(&sources, timeout, events)?
                }
                None => self.runtime.wait_for(&app_sources, timeout, events)?,
            };
        }
        if let Some(stats) = &self.stats {
            stats.poll_wakeups.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn is_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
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
    /// [`crate::RunOptions::text_scale_limits`].
    text_limits: &'static [(SurfaceId, f32)],
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TextLook {
    scale: f32,
    bold: bool,
    reduce_transparency: bool,
    high_contrast: bool,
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
                high_contrast: config.high_contrast(),
                double_click: crystal_config::double_click(config),
            }),
            text_limits: &[],
        }
    }

    fn with_text_limits(mut self, limits: &'static [(SurfaceId, f32)]) -> Self {
        self.text_limits = limits;
        self
    }

    /// The parts that are not per surface: caret blinking and the
    /// double-click time.
    fn apply_globals(self) {
        widgets::set_steady_caret(!self.motion.enabled());
        if let Some(text) = self.text {
            event::set_double_click_duration(text.double_click);
            // Views measure menus and tooltips before layout at the
            // configured scale; only capped surfaces draw smaller.
            crate::text::set_view_text_scale(text.scale.clamp(0.75, 2.0));
        }
    }

    fn apply<Msg>(self, st: &mut SurfaceState<Msg>) {
        st.motion_policy = self.motion;
        let Some(text) = self.text else {
            return;
        };
        let limit = self
            .text_limits
            .iter()
            .find(|(id, _)| *id == st.id)
            .map_or(f32::INFINITY, |&(_, limit)| limit);
        let relayout =
            st.theme.set_text_scale(text.scale.min(limit)) | st.theme.set_bold_text(text.bold);
        if relayout {
            st.tree.mark_all_layout_dirty();
        }
        if st.theme.set_reduce_transparency(text.reduce_transparency)
            | st.theme.set_high_contrast(text.high_contrast)
        {
            st.tree.mark_all_paint_dirty();
        }
    }
}

/// Sets the view text scale to one surface's own (capped) scale while its
/// view is built, laid out, and painted, so controls sized by
/// [`crate::text::control_scale`] match that surface's text; dropping it
/// restores the configured scale for everything else.
struct SurfaceTextScale(f32);

impl SurfaceTextScale {
    fn save() -> Self {
        Self(crate::text::view_text_scale())
    }

    fn enter(theme: &crate::theme::Theme) {
        crate::text::set_view_text_scale(theme.text_scale().clamp(0.75, 2.0));
    }
}

impl Drop for SurfaceTextScale {
    fn drop(&mut self) {
        crate::text::set_view_text_scale(self.0);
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
            SurfaceAction::InputMethodGrabKeyboard => runtime.input_method_grab_keyboard()?,
            SurfaceAction::InputMethodReleaseKeyboard => runtime.input_method_release_keyboard()?,
            SurfaceAction::InputMethodCommit {
                serial,
                commit,
                preedit,
                delete,
            } => runtime.input_method_commit(
                serial,
                commit.as_deref(),
                preedit
                    .as_ref()
                    .map(|(text, begin, end)| (text.as_str(), *begin, *end)),
                delete,
            )?,
            SurfaceAction::VirtualKeyboardKeymap(keymap) => {
                runtime.virtual_keyboard_keymap(&keymap)?;
            }
            SurfaceAction::VirtualKeyboardKey { key, pressed } => {
                runtime.virtual_keyboard_key(key, pressed)?;
            }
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
        config.preferences.insert("contrast".into(), "on".into());
        let look = Look::of(Some(&config));
        let mut st: SurfaceState<()> =
            SurfaceState::new(SurfaceId::PRIMARY, 64, 64, Scale::ONE, true);
        look.apply(&mut st);
        assert!(!st.motion_policy.enabled());
        assert!(st.theme.text_scale() > 1.0);
        assert!(st.theme.high_contrast());
        assert!(!st.theme.glass_enabled());
        // A capped surface takes the text scale only up to its limit.
        let capped = look.with_text_limits(&[(SurfaceId::PRIMARY, 1.1)]);
        capped.apply(&mut st);
        assert!((st.theme.text_scale() - 1.1).abs() < 1e-6);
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
