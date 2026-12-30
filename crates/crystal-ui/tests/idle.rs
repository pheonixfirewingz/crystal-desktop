//! Event-loop idle and multi-surface verification tests for `crystal-ui`.
//!
//! Verifies:
//! 1. An unchanged window makes **zero** poll wakeups and **zero** buffer
//!    commits over a full 10-second idle interval (`plan/framework.md`:
//!    "Idle tests assert zero wakeups for an unchanged window over 10 seconds").
//! 2. `crystal_theme_v1` events mark the tree dirty once when tokens visually
//!    change, and duplicate theme deliveries cause zero redraws.
//! 3. One `run_with_options` loop drives multiple surfaces (`SurfaceId::PRIMARY`
//!    plus secondary surfaces), each with its own retained widget tree, glass
//!    regions, and damage buffer commits.

use crystal_renderer::{GlassRegion, Rect, ThemeWire, Tokens};
use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixListener;
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::client::{SurfaceId, SurfaceSpec, protocol};
use crystal_ui::geom::{Insets, Radii, Scale};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Column, PanelBox, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::WidgetGlass;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Chip, Divider, Icon, IconButton, Label};
use crystal_ui::{
    App, Breakpoint, Redraw, RunOptions, RunStats, Source, SourceSet, UpdateCx, ViewCx,
};
use crystal_wayland::{Arguments, Connection, Reader};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static SOCKET_SEQ: AtomicU32 = AtomicU32::new(1);

fn unique_socket_path(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let seq = SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
    PathBuf::from(format!("/tmp/crystal-ui-{tag}-{pid}-{seq}.sock"))
}

#[derive(Debug, Default)]
struct MockSurface {
    xdg_surface: Option<u32>,
    toplevel: Option<u32>,
    title: String,
    configure_size: (u32, u32),
    configured: bool,
    attached_buffer: Option<u32>,
    pending_damage: Vec<Rect>,
    last_committed_damage: Vec<Rect>,
    pending_callbacks: Vec<u32>,
    commit_count: u64,
    glass_regions: Vec<GlassRegion>,
}

struct MockWaylandServer {
    path: PathBuf,
    listener: UnixListener,
    conn: Option<Connection>,
    registry_id: u32,
    compositor_id: u32,
    shm_id: u32,
    wm_base_id: u32,
    theme_id: u32,
    glass_id: u32,
    pools: HashSet<u32>,
    buffers: HashSet<u32>,
    surfaces: BTreeMap<u32, MockSurface>,
    xdg_to_wl: HashMap<u32, u32>,
    toplevel_to_wl: HashMap<u32, u32>,
    total_commits: u64,
    next_serial: u32,
    /// Offers a seat with a pointer.
    has_seat: bool,
    seat_id: u32,
    pointer_id: u32,
}

impl MockWaylandServer {
    fn bind(tag: &str) -> io::Result<Self> {
        let path = unique_socket_path(tag);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            path,
            listener,
            conn: None,
            registry_id: 0,
            compositor_id: 0,
            shm_id: 0,
            wm_base_id: 0,
            theme_id: 0,
            glass_id: 0,
            pools: HashSet::new(),
            buffers: HashSet::new(),
            surfaces: BTreeMap::new(),
            xdg_to_wl: HashMap::new(),
            toplevel_to_wl: HashMap::new(),
            total_commits: 0,
            next_serial: 1,
            has_seat: false,
            seat_id: 0,
            pointer_id: 0,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn accept_if_needed(&mut self, timeout: Duration) -> io::Result<()> {
        if self.conn.is_some() {
            return Ok(());
        }
        let mut pfd = [PollFd::readable(self.listener.as_fd())];
        let _ = crystal_sys::poll::wait(&mut pfd, Some(timeout))?;
        match self.listener.accept() {
            Ok((stream, _addr)) => {
                let conn = Connection::from_stream(stream)?;
                conn.set_nonblocking(true)?;
                self.conn = Some(conn);
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn pump(&mut self, timeout: Duration) -> io::Result<()> {
        self.accept_if_needed(timeout)?;
        let Some(conn) = self.conn.as_ref() else {
            return Ok(());
        };
        if !conn.has_buffered_message() {
            let mut pfd = [PollFd::readable(conn.as_fd())];
            let _ = crystal_sys::poll::wait(&mut pfd, Some(timeout))?;
        }
        loop {
            let msg = match self.conn.as_mut().unwrap().try_receive()? {
                Some(m) => m,
                None => break,
            };
            self.handle_message(msg)?;
        }
        Ok(())
    }

    fn handle_message(&mut self, msg: crystal_wayland::Message) -> io::Result<()> {
        let sender = msg.sender_id;
        let op = msg.opcode;

        if sender == 1 && op == 1 {
            // wl_display.get_registry(new_id)
            let reg_id = Reader::new(&msg.body).uint()?;
            self.registry_id = reg_id;
            let globals = [
                (1u32, "wl_compositor", 4u32),
                (2u32, "wl_shm", 1u32),
                (3u32, "xdg_wm_base", 6u32),
                (4u32, "crystal_theme_v1", protocol::CRYSTAL_THEME_VERSION),
                (5u32, "crystal_glass_v1", protocol::CRYSTAL_GLASS_VERSION),
            ];
            let conn = self.conn.as_mut().unwrap();
            for (name, iface, ver) in globals {
                conn.send(
                    reg_id,
                    0,
                    Arguments::new().uint(name).string(iface).uint(ver),
                )?;
            }
            if self.has_seat {
                conn.send(
                    reg_id,
                    0,
                    Arguments::new().uint(6).string("wl_seat").uint(5),
                )?;
            }
            return Ok(());
        }

        if sender == self.seat_id && op == 0 {
            // wl_seat.get_pointer(new_id)
            self.pointer_id = Reader::new(&msg.body).uint()?;
            return Ok(());
        }

        if sender == 1 && op == 0 {
            // wl_display.sync(new_id)
            let cb_id = Reader::new(&msg.body).uint()?;
            self.conn
                .as_mut()
                .unwrap()
                .send(cb_id, 0, Arguments::new().uint(0))?;
            return Ok(());
        }

        if sender == self.registry_id && op == 0 {
            // wl_registry.bind(name, interface, version, new_id)
            let mut r = Reader::new(&msg.body);
            let _name = r.uint()?;
            let iface = r.string()?.to_owned();
            let _ver = r.uint()?;
            let id = r.uint()?;
            match iface.as_str() {
                "wl_compositor" => self.compositor_id = id,
                "wl_shm" => {
                    self.shm_id = id;
                    self.conn.as_mut().unwrap().register_fd_event(id, 0, 1);
                }
                "xdg_wm_base" => self.wm_base_id = id,
                "crystal_theme_v1" => {
                    self.theme_id = id;
                    self.send_theme(&Tokens::default())?;
                }
                "crystal_glass_v1" => self.glass_id = id,
                "wl_seat" => {
                    self.seat_id = id;
                    // capabilities(pointer)
                    self.conn
                        .as_mut()
                        .unwrap()
                        .send(id, 0, Arguments::new().uint(1))?;
                }
                _ => {}
            }
            return Ok(());
        }

        if sender == self.compositor_id && op == 0 {
            // wl_compositor.create_surface(new_id)
            let wl_surface = Reader::new(&msg.body).uint()?;
            self.surfaces.insert(
                wl_surface,
                MockSurface {
                    configure_size: (480, 320),
                    ..Default::default()
                },
            );
            return Ok(());
        }

        if sender == self.wm_base_id && op == 2 {
            // xdg_wm_base.get_xdg_surface(new_id, wl_surface)
            let mut r = Reader::new(&msg.body);
            let xdg_surface = r.uint()?;
            let wl_surface = r.uint()?;
            self.xdg_to_wl.insert(xdg_surface, wl_surface);
            if let Some(s) = self.surfaces.get_mut(&wl_surface) {
                s.xdg_surface = Some(xdg_surface);
            }
            return Ok(());
        }

        if let Some(&wl_surface) = self.xdg_to_wl.get(&sender) {
            if op == 1 {
                // xdg_surface.get_toplevel(new_id)
                let toplevel = Reader::new(&msg.body).uint()?;
                self.toplevel_to_wl.insert(toplevel, wl_surface);
                if let Some(s) = self.surfaces.get_mut(&wl_surface) {
                    s.toplevel = Some(toplevel);
                }
            }
            return Ok(());
        }

        if let Some(&wl_surface) = self.toplevel_to_wl.get(&sender) {
            if op == 2 {
                // xdg_toplevel.set_title(title)
                let title = Reader::new(&msg.body).string()?.to_owned();
                if let Some(s) = self.surfaces.get_mut(&wl_surface) {
                    if title == "Panel" {
                        s.configure_size = (320, 120);
                    } else if title == "Wide" {
                        s.configure_size = (800, 320);
                    }
                    s.title = title;
                }
            }
            return Ok(());
        }

        if sender == self.shm_id && op == 0 {
            // wl_shm.create_pool(new_id, size) + fd
            let pool_id = Reader::new(&msg.body).uint()?;
            self.pools.insert(pool_id);
            return Ok(());
        }

        if self.pools.contains(&sender) && op == 0 {
            // wl_shm_pool.create_buffer(new_id, offset, width, height, stride, format)
            let buf_id = Reader::new(&msg.body).uint()?;
            self.buffers.insert(buf_id);
            return Ok(());
        }

        if sender == self.glass_id && op == protocol::GLASS_REQ_SET_REGIONS {
            let mut r = Reader::new(&msg.body);
            let wl_surface = r.uint()?;
            let bytes = r.array()?;
            if let Some(regions) = GlassRegion::decode_slice(bytes)
                && let Some(s) = self.surfaces.get_mut(&wl_surface)
            {
                s.glass_regions = regions;
            }
            return Ok(());
        }

        if self.surfaces.contains_key(&sender) {
            match op {
                1 => {
                    // wl_surface.attach(buffer, x, y)
                    let buf_id = Reader::new(&msg.body).uint()?;
                    if let Some(s) = self.surfaces.get_mut(&sender) {
                        s.attached_buffer = (buf_id != 0).then_some(buf_id);
                    }
                }
                3 => {
                    // wl_surface.frame(callback)
                    let cb_id = Reader::new(&msg.body).uint()?;
                    if let Some(s) = self.surfaces.get_mut(&sender) {
                        s.pending_callbacks.push(cb_id);
                    }
                }
                9 => {
                    // wl_surface.damage_buffer(x, y, w, h)
                    let mut r = Reader::new(&msg.body);
                    let x = r.int()?;
                    let y = r.int()?;
                    let w = r.int()?.max(0) as u32;
                    let h = r.int()?.max(0) as u32;
                    if let Some(s) = self.surfaces.get_mut(&sender) {
                        s.pending_damage.push(Rect {
                            x,
                            y,
                            width: w,
                            height: h,
                        });
                    }
                }
                6 => {
                    // wl_surface.commit
                    let mut to_configure = None;
                    let mut to_release = None;
                    let mut callbacks = Vec::new();
                    if let Some(s) = self.surfaces.get_mut(&sender) {
                        if !s.configured {
                            s.configured = true;
                            if let (Some(xdg), Some(top)) = (s.xdg_surface, s.toplevel) {
                                let serial = self.next_serial;
                                self.next_serial += 1;
                                to_configure = Some((xdg, top, s.configure_size, serial));
                            }
                        } else if let Some(buf_id) = s.attached_buffer {
                            s.commit_count += 1;
                            self.total_commits += 1;
                            s.last_committed_damage = std::mem::take(&mut s.pending_damage);
                            to_release = Some(buf_id);
                            callbacks = std::mem::take(&mut s.pending_callbacks);
                        }
                    }
                    let conn = self.conn.as_mut().unwrap();
                    if let Some((xdg, top, (w, h), serial)) = to_configure {
                        conn.send(
                            top,
                            0,
                            Arguments::new().int(w as i32).int(h as i32).array(&[]),
                        )?;
                        conn.send(xdg, 0, Arguments::new().uint(serial))?;
                    }
                    if let Some(buf_id) = to_release {
                        conn.send(buf_id, 0, Arguments::new())?;
                    }
                    for cb in callbacks {
                        conn.send(cb, 0, Arguments::new().uint(1))?;
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    fn send_theme(&mut self, tokens: &Tokens) -> io::Result<()> {
        if self.theme_id == 0 {
            return Ok(());
        }
        let wire = ThemeWire::from_tokens(tokens);
        self.conn.as_mut().unwrap().send(
            self.theme_id,
            protocol::THEME_EVT_TOKENS,
            Arguments::new()
                .uint(wire.side)
                .uint(wire.k)
                .uint(wire.luma)
                .uint(wire.accent)
                .uint(wire.flags),
        )
    }

    fn send_surface_theme(&mut self, wl_surface: u32, tokens: &Tokens) -> io::Result<()> {
        if self.theme_id == 0 {
            return Ok(());
        }
        let wire = ThemeWire::from_tokens(tokens);
        self.conn.as_mut().unwrap().send(
            self.theme_id,
            protocol::THEME_EVT_SURFACE_TOKENS,
            Arguments::new()
                .object(wl_surface)
                .uint(wire.side)
                .uint(wire.k)
                .uint(wire.luma)
                .uint(wire.accent)
                .uint(wire.flags),
        )
    }

    fn send_layout(&mut self, compact: bool) -> io::Result<()> {
        if self.theme_id == 0 {
            return Ok(());
        }
        let value = if compact {
            protocol::LAYOUT_COMPACT
        } else {
            protocol::LAYOUT_DESKTOP
        };
        self.conn.as_mut().unwrap().send(
            self.theme_id,
            protocol::THEME_EVT_LAYOUT,
            Arguments::new().uint(value),
        )
    }
}

impl Drop for MockWaylandServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Clone, Copy, Debug)]
enum TestMsg {
    Activated,
}

struct IdleTestApp {
    quit_waker: Arc<Waker>,
}

impl App for IdleTestApp {
    type Msg = TestMsg;

    fn update(&mut self, _msg: Self::Msg, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    fn view(&self, _cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg> {
        Node::panel_box(
            PanelBox::new(
                Column::new(vec![
                    Node::label(
                        Label::new("Crystal UI Idle Verification").with_style(TextStyle::title()),
                    ),
                    Row::new(vec![
                        Node::icon(Icon::new(IconName::ShieldHalved)),
                        Node::button(
                            Button::new("Confirm")
                                .primary()
                                .on_click(TestMsg::Activated),
                        ),
                        Node::icon_button(IconButton::new(IconName::Gear, "Settings")),
                        Node::chip(Chip::new("Zero Idle").selected(true)),
                    ])
                    .with_gap(8.0)
                    .node(),
                    Node::divider(Divider::horizontal()),
                ])
                .with_gap(12.0)
                .node(),
            )
            .with_padding(Insets::all(16.0))
            .with_radii(Radii::uniform(18.0))
            .with_glass(WidgetGlass::WindowFrame),
        )
    }

    fn view_surface(&self, surface: SurfaceId, cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg> {
        if surface == SurfaceId::PRIMARY {
            self.view(cx)
        } else {
            Node::panel_box(
                PanelBox::new(
                    Row::new(vec![
                        Node::icon(Icon::new(IconName::Bell)),
                        Node::label(Label::new("Floating Panel").with_style(TextStyle::caption())),
                    ])
                    .with_gap(8.0)
                    .node(),
                )
                .with_padding(Insets::all(10.0))
                .with_radii(Radii::uniform(16.0))
                .with_glass(WidgetGlass::Glass { floating: true }),
            )
        }
    }

    fn sources(&self) -> SourceSet<'_> {
        SourceSet::single(Source::new(1, self.quit_waker.as_fd()))
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
        if id == 1 {
            let _ = self.quit_waker.drain();
            cx.quit();
        }
        Redraw::None
    }
}

#[test]
fn unchanged_window_makes_zero_wakeups_over_10_seconds() {
    let mut server = MockWaylandServer::bind("idle10s").expect("bind mock Wayland socket");
    let sock_path = server.path().to_path_buf();
    let quit_waker = Arc::new(Waker::new().expect("create quit waker"));
    let stats = Arc::new(RunStats::default());

    let app_waker = Arc::clone(&quit_waker);
    let app_stats = Arc::clone(&stats);
    let client_thread = std::thread::spawn(move || {
        let options = RunOptions {
            wayland_socket: Some(sock_path),
            extra_surfaces: Vec::new(),
            scale: Scale::ONE,
            font_override: None,
            ui_font_only: false,
            stats: Some(app_stats),
            stream: None,
            config: None,
            text_scale_limits: &[],
        };
        crystal_ui::run_with_options(
            SurfaceSpec::toplevel("Idle Window", "crystal.test.idle", (480, 320)),
            options,
            IdleTestApp {
                quit_waker: app_waker,
            },
        )
    });

    // Drive handshake, xdg_surface configure, initial glass region declaration,
    // and first frame commit.
    let start = Instant::now();
    while server.total_commits < 1 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out waiting for initial frame commit"
        );
        server
            .pump(Duration::from_millis(20))
            .expect("pump mock server");
    }

    // Give the client thread a moment to receive wl_callback.done + wl_buffer.release
    // and park in `crystal_sys::poll::wait` with `timeout = None`.
    std::thread::sleep(Duration::from_millis(120));
    server
        .pump(Duration::from_millis(10))
        .expect("drain post-frame messages");

    assert_eq!(server.total_commits, 1);
    assert_eq!(stats.frames_committed(), 1);
    let primary_surf = server.surfaces.values().next().expect("primary surface");
    assert_eq!(
        primary_surf.glass_regions.len(),
        1,
        "WidgetGlass::WindowFrame should declare 1 glass region via crystal_glass_v1"
    );

    let wakeups_before = stats.poll_wakeups();
    let commits_before = server.total_commits;

    // Hold the unchanged window completely idle for 10 full seconds.
    std::thread::sleep(Duration::from_secs(10));

    let wakeups_after = stats.poll_wakeups();
    let commits_after = server.total_commits;
    assert_eq!(
        wakeups_after, wakeups_before,
        "expected ZERO poll wakeups over 10 s for an unchanged window (before={wakeups_before}, after={wakeups_after})"
    );
    assert_eq!(
        commits_after, commits_before,
        "expected ZERO frame commits over 10 s for an unchanged window"
    );

    // Delivering a visually changed `crystal_theme_v1.tokens` event marks the
    // tree dirty once and produces exactly one repaint commit.
    let dim_tokens = Tokens::derive(0.12, None, None, true);
    server
        .send_theme(&dim_tokens)
        .expect("send dim theme tokens");
    let theme_start = Instant::now();
    while server.total_commits < commits_after + 1 {
        assert!(
            theme_start.elapsed() < Duration::from_secs(3),
            "timed out waiting for theme repaint commit"
        );
        server
            .pump(Duration::from_millis(20))
            .expect("pump theme commit");
    }
    std::thread::sleep(Duration::from_millis(80));
    server.pump(Duration::from_millis(10)).unwrap();
    assert_eq!(server.total_commits, commits_after + 1);

    // Delivering the identical theme tokens again must NOT trigger a redraw.
    server
        .send_theme(&dim_tokens)
        .expect("send duplicate dim theme tokens");
    std::thread::sleep(Duration::from_millis(80));
    server.pump(Duration::from_millis(10)).unwrap();
    assert_eq!(
        server.total_commits,
        commits_after + 1,
        "duplicate crystal_theme_v1 tokens must not trigger another frame commit"
    );

    // Wake the app's registered SourceSet fd to quit cleanly.
    quit_waker.wake();
    client_thread
        .join()
        .expect("join client thread")
        .expect("run_with_options clean exit");
}

#[test]
fn one_run_loop_drives_multiple_surfaces_with_independent_trees() {
    let mut server = MockWaylandServer::bind("multisurf").expect("bind mock Wayland socket");
    let sock_path = server.path().to_path_buf();
    let quit_waker = Arc::new(Waker::new().expect("create quit waker"));
    let stats = Arc::new(RunStats::default());

    let app_waker = Arc::clone(&quit_waker);
    let app_stats = Arc::clone(&stats);
    let secondary_id = SurfaceId(1);
    let client_thread = std::thread::spawn(move || {
        let options = RunOptions {
            wayland_socket: Some(sock_path),
            extra_surfaces: vec![(
                secondary_id,
                SurfaceSpec::toplevel("Panel", "crystal.test.panel", (320, 120)),
            )],
            scale: Scale::ONE,
            font_override: None,
            ui_font_only: false,
            stats: Some(app_stats),
            stream: None,
            config: None,
            text_scale_limits: &[],
        };
        crystal_ui::run_with_options(
            SurfaceSpec::toplevel("Main", "crystal.test.main", (480, 320)),
            options,
            IdleTestApp {
                quit_waker: app_waker,
            },
        )
    });

    let start = Instant::now();
    while server.total_commits < 2 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out waiting for both surfaces to commit their initial frame"
        );
        server
            .pump(Duration::from_millis(20))
            .expect("pump multi-surface server");
    }
    std::thread::sleep(Duration::from_millis(80));
    server.pump(Duration::from_millis(10)).unwrap();

    assert_eq!(server.surfaces.len(), 2);
    let mut main_wl = 0u32;
    let mut panel_wl = 0u32;
    for (&wl_id, surf) in &server.surfaces {
        assert_eq!(surf.commit_count, 1);
        assert_eq!(surf.glass_regions.len(), 1);
        if surf.title == "Panel" {
            panel_wl = wl_id;
            assert_eq!(
                surf.last_committed_damage,
                vec![Rect {
                    x: 0,
                    y: 0,
                    width: 320,
                    height: 120,
                }]
            );
        } else {
            main_wl = wl_id;
            assert_eq!(
                surf.last_committed_damage,
                vec![Rect {
                    x: 0,
                    y: 0,
                    width: 480,
                    height: 320,
                }]
            );
        }
    }
    assert_ne!(main_wl, 0);
    assert_ne!(panel_wl, 0);

    // Send a per-surface `crystal_theme_v1.surface_tokens` update to the Panel
    // surface only; verify only the Panel surface repaints and Main stays at 1 commit.
    let panel_dim = Tokens::derive(0.10, None, None, true);
    server
        .send_surface_theme(panel_wl, &panel_dim)
        .expect("send per-surface theme");
    let step_start = Instant::now();
    while server.total_commits < 3 {
        assert!(
            step_start.elapsed() < Duration::from_secs(3),
            "timed out waiting for per-surface theme repaint"
        );
        server.pump(Duration::from_millis(20)).unwrap();
    }
    std::thread::sleep(Duration::from_millis(60));
    server.pump(Duration::from_millis(10)).unwrap();

    assert_eq!(server.surfaces[&main_wl].commit_count, 1);
    assert_eq!(server.surfaces[&panel_wl].commit_count, 2);

    quit_waker.wake();
    client_thread
        .join()
        .expect("join client thread")
        .expect("run_with_options clean exit");
}

struct LayoutTestApp {
    quit_waker: Arc<Waker>,
    observed: Arc<Mutex<Vec<(SurfaceId, Breakpoint, bool)>>>,
}

impl App for LayoutTestApp {
    type Msg = TestMsg;

    fn update(&mut self, _msg: Self::Msg, _cx: &mut UpdateCx) -> Redraw {
        Redraw::None
    }

    fn view(&self, _cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg> {
        Node::label(Label::new("layout"))
    }

    fn view_surface(&self, surface: SurfaceId, cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg> {
        self.observed
            .lock()
            .unwrap()
            .push((surface, cx.breakpoint(), cx.is_compact()));
        Node::label(Label::new(if cx.is_compact() {
            "compact"
        } else {
            "desktop"
        }))
    }

    fn sources(&self) -> SourceSet<'_> {
        SourceSet::single(Source::new(1, self.quit_waker.as_fd()))
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
        if id == 1 {
            let _ = self.quit_waker.drain();
            cx.quit();
        }
        Redraw::None
    }
}

#[test]
fn layout_event_overrides_surface_width_breakpoint() {
    assert_eq!(Breakpoint::from_logical_width(639.0), Breakpoint::Compact);
    assert_eq!(Breakpoint::from_logical_width(640.0), Breakpoint::Desktop);

    let mut server = MockWaylandServer::bind("layout").expect("bind mock Wayland socket");
    let sock_path = server.path().to_path_buf();
    let quit_waker = Arc::new(Waker::new().expect("create quit waker"));
    let observed = Arc::new(Mutex::new(Vec::new()));

    let app_waker = Arc::clone(&quit_waker);
    let app_observed = Arc::clone(&observed);
    let wide_id = SurfaceId(1);
    let client_thread = std::thread::spawn(move || {
        let options = RunOptions {
            wayland_socket: Some(sock_path),
            extra_surfaces: vec![(
                wide_id,
                SurfaceSpec::toplevel("Wide", "crystal.test.wide", (800, 320)),
            )],
            scale: Scale::ONE,
            font_override: None,
            ui_font_only: false,
            stats: None,
            stream: None,
            config: None,
            text_scale_limits: &[],
        };
        crystal_ui::run_with_options(
            SurfaceSpec::toplevel("Narrow", "crystal.test.narrow", (480, 320)),
            options,
            LayoutTestApp {
                quit_waker: app_waker,
                observed: app_observed,
            },
        )
    });

    let wait_commits = |server: &mut MockWaylandServer, target: u64| {
        let start = Instant::now();
        while server.total_commits < target {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out waiting for {target} commits (at {})",
                server.total_commits
            );
            server.pump(Duration::from_millis(20)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(60));
        server.pump(Duration::from_millis(10)).unwrap();
    };

    // Initial frames without a `layout` event fall back to each surface's own width:
    // Narrow (480) -> Compact, Wide (800) -> Desktop.
    wait_commits(&mut server, 2);
    {
        let log = observed.lock().unwrap();
        assert!(log.contains(&(SurfaceId::PRIMARY, Breakpoint::Compact, true)));
        assert!(log.contains(&(wide_id, Breakpoint::Desktop, false)));
    }
    observed.lock().unwrap().clear();

    // `LAYOUT_COMPACT` switches the 800px surface to Compact, leaving the already-Compact
    // 480px surface alone (1 commit total).
    server.send_layout(true).expect("send compact layout");
    wait_commits(&mut server, 3);
    assert_eq!(server.total_commits, 3);
    {
        let log = observed.lock().unwrap();
        assert_eq!(log.as_slice(), &[(wide_id, Breakpoint::Compact, true)]);
    }
    observed.lock().unwrap().clear();

    // Sending `LAYOUT_COMPACT` again is a no-op (0 commits).
    server
        .send_layout(true)
        .expect("send duplicate compact layout");
    std::thread::sleep(Duration::from_millis(60));
    server.pump(Duration::from_millis(10)).unwrap();
    assert_eq!(server.total_commits, 3);
    assert!(observed.lock().unwrap().is_empty());

    // `LAYOUT_DESKTOP` switches the 800px surface back to Desktop, while the
    // 480px surface stays Compact because its own logical width is below 640px (1 commit).
    server.send_layout(false).expect("send desktop layout");
    wait_commits(&mut server, 4);
    assert_eq!(server.total_commits, 4);
    {
        let log = observed.lock().unwrap();
        assert_eq!(log.as_slice(), &[(wide_id, Breakpoint::Desktop, false)]);
    }

    quit_waker.wake();
    client_thread
        .join()
        .expect("join client thread")
        .expect("run_with_options clean exit");
}

/// Redraws whenever its source or the pointer asks.
struct BusyApp {
    quit: Arc<Waker>,
    redraw: Arc<Waker>,
    updates: u32,
}

impl App for BusyApp {
    type Msg = ();

    fn update(&mut self, _msg: (), _cx: &mut UpdateCx) -> Redraw {
        self.updates += 1;
        Redraw::View
    }

    fn view(&self, _cx: &mut ViewCx<'_, ()>) -> Node<()> {
        Node::panel_box(PanelBox::new(Node::label(Label::new(format!(
            "Update {}",
            self.updates
        )))))
        .on_pointer_down(|_| ())
        .on_pointer_drag(|_| ())
        .fill_width()
        .height_px(300.0)
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::single(Source::new(1, self.quit.as_fd()));
        sources.push(Source::new(2, self.redraw.as_fd()));
        sources
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
        if id == 1 {
            self.quit.drain();
            cx.quit();
            return Redraw::None;
        }
        self.redraw.drain();
        self.updates += 1;
        Redraw::View
    }
}

#[test]
fn apps_draw_at_most_24_frames_a_second_and_sleep_between_them() {
    let mut server = MockWaylandServer::bind("pace").expect("bind mock Wayland socket");
    server.has_seat = true;
    let quit = Arc::new(Waker::new().unwrap());
    let redraw = Arc::new(Waker::new().unwrap());
    let stats = Arc::new(RunStats::default());
    let options = RunOptions {
        wayland_socket: Some(server.path().to_path_buf()),
        stats: Some(Arc::clone(&stats)),
        ..RunOptions::default()
    };
    let app = BusyApp {
        quit: Arc::clone(&quit),
        redraw: Arc::clone(&redraw),
        updates: 0,
    };
    let client = std::thread::spawn(move || {
        crystal_ui::run_with_options(
            SurfaceSpec::toplevel("Busy", "crystal.test.busy", (480, 320)),
            options,
            app,
        )
    });
    let start = Instant::now();
    while server.total_commits < 1 || server.pointer_id == 0 {
        assert!(start.elapsed() < Duration::from_secs(5), "no first frame");
        server.pump(Duration::from_millis(20)).unwrap();
    }
    let run = |server: &mut MockWaylandServer, mut step: Box<dyn FnMut(&mut MockWaylandServer)>| {
        std::thread::sleep(Duration::from_millis(100));
        server.pump(Duration::from_millis(1)).unwrap();
        let (frames, wakeups) = (server.total_commits, stats.poll_wakeups());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            step(server);
            server.pump(Duration::from_millis(4)).unwrap();
        }
        // The last change is drawn too, once its turn comes.
        std::thread::sleep(Duration::from_millis(60));
        server.pump(Duration::from_millis(1)).unwrap();
        (
            server.total_commits - frames,
            stats.poll_wakeups() - wakeups,
        )
    };

    let source = Arc::clone(&redraw);
    let (frames, _) = run(&mut server, Box::new(move |_| source.wake()));
    assert!((10..=27).contains(&frames), "{frames} frames from a source");

    // A dragged pointer reports far more often than the app draws; the app
    // wakes about once per frame for it, not once per report.
    let surface = *server.surfaces.keys().next().unwrap();
    let pointer = server.pointer_id;
    let conn = server.conn.as_mut().unwrap();
    let at = |x: i32| Arguments::new().uint(0).int(x << 8).int(100 << 8);
    let enter = Arguments::new()
        .uint(1)
        .object(surface)
        .int(50 << 8)
        .int(100 << 8);
    conn.send(pointer, 0, enter).unwrap();
    let press = Arguments::new().uint(2).uint(0).uint(0x110).uint(1);
    conn.send(pointer, 3, press).unwrap();
    let mut x = 0;
    let (frames, wakeups) = run(
        &mut server,
        Box::new(move |server| {
            x = (x + 1) % 200;
            let conn = server.conn.as_mut().unwrap();
            conn.send(pointer, 2, at(100 + x)).unwrap();
        }),
    );
    assert!((10..=27).contains(&frames), "{frames} frames from a drag");
    assert!(wakeups <= 2 * 27, "{wakeups} wakeups for {frames} frames");

    quit.wake();
    client.join().unwrap().unwrap();
}
