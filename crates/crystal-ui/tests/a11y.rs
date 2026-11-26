//! `crystal_a11y_provider_v1` end to end against a mock compositor: no work
//! while nobody asks, sealed snapshots without secrets, actions that run the
//! node's own message, and `changed` only while subscribed.

use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixListener;
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::a11y::{Role, Semantics, StateFlags};
use crystal_ui::client::{SurfaceSpec, protocol};
use crystal_ui::geom::{Point, Scale};
use crystal_ui::layout::Column;
use crystal_ui::tree::{Node, WidgetId};
use crystal_ui::widgets::{Button, Label, TextField};
use crystal_ui::{App, Redraw, RunOptions, RunStats, Source, SourceSet, UpdateCx, ViewCx};
use crystal_wayland::a11y::{A11ySnapshot, MAX_SNAPSHOT_BYTES, decode};
use crystal_wayland::{Arguments, Connection, Reader};
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const SECRET: &str = "hunter2-swordfish";

#[derive(Clone, Debug)]
enum Msg {
    Clicked,
    Field,
}

struct TestApp {
    clicks: Arc<AtomicU32>,
    password: TextField,
    quit: Arc<Waker>,
    /// Woken by the test to type one character into the password field.
    poke: Arc<Waker>,
}

impl App for TestApp {
    type Msg = Msg;

    fn view(&self, _cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        let field = |_: Point| Msg::Field;
        Node::column(Column::new(vec![
            Node::label(Label::new(format!(
                "Clicked {}",
                self.clicks.load(Ordering::Relaxed)
            ))),
            Node::button(Button::new("Press me").on_click(Msg::Clicked)).key("press"),
            self.password
                .node(field, field, Msg::Field, Msg::Field)
                .key("password")
                .semantics(Semantics::new().with_label("Password")),
            Node::button(Button::new("Off").disabled(true).on_click(Msg::Clicked)).key("off"),
        ]))
    }

    fn update(&mut self, msg: Msg, _cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Clicked => {
                self.clicks.fetch_add(1, Ordering::Relaxed);
                Redraw::View
            }
            Msg::Field => Redraw::None,
        }
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::single(Source::new(1, self.quit.as_fd()));
        sources.push(Source::new(2, self.poke.as_fd()));
        sources
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
        if id == 2 {
            let _ = self.poke.drain();
            let _ = self.password.insert_text("x");
            return Redraw::View;
        }
        let _ = self.quit.drain();
        cx.quit();
        Redraw::None
    }
}

/// A compositor that speaks just enough Wayland to configure one toplevel,
/// take SHM commits, and play the a11y broker.
struct Mock {
    path: PathBuf,
    listener: UnixListener,
    conn: Option<Connection>,
    registry: u32,
    compositor: u32,
    shm: u32,
    wm_base: u32,
    a11y: u32,
    pools: HashSet<u32>,
    surface: u32,
    xdg_surface: u32,
    toplevel: u32,
    configured: bool,
    attached: Option<u32>,
    callbacks: Vec<u32>,
    commits: u32,
    snapshots: Vec<(u32, File, u32)>,
    changed: Vec<u32>,
    performed: Vec<(u32, u32)>,
    private: Vec<u32>,
    /// The generation of the latest snapshot taken.
    generation: u64,
}

impl Mock {
    fn bind(name: &str) -> io::Result<Self> {
        let path = PathBuf::from(format!(
            "/tmp/crystal-ui-a11y-{}-{name}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            path,
            listener,
            conn: None,
            registry: 0,
            compositor: 0,
            shm: 0,
            wm_base: 0,
            a11y: 0,
            pools: HashSet::new(),
            surface: 0,
            xdg_surface: 0,
            toplevel: 0,
            configured: false,
            attached: None,
            callbacks: Vec::new(),
            commits: 0,
            snapshots: Vec::new(),
            changed: Vec::new(),
            performed: Vec::new(),
            private: Vec::new(),
            generation: 0,
        })
    }

    fn conn(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("client connected")
    }

    fn pump(&mut self, timeout: Duration) {
        if self.conn.is_none() {
            let mut pfd = [PollFd::readable(self.listener.as_fd())];
            let _ = crystal_sys::poll::wait(&mut pfd, Some(timeout));
            if let Ok((stream, _)) = self.listener.accept() {
                let conn = Connection::from_stream(stream).unwrap();
                conn.set_nonblocking(true).unwrap();
                self.conn = Some(conn);
            }
            return;
        }
        if !self.conn().has_buffered_message() {
            let mut pfd = [PollFd::readable(self.conn.as_ref().unwrap().as_fd())];
            let _ = crystal_sys::poll::wait(&mut pfd, Some(timeout));
        }
        while let Some(message) = self.conn().try_receive().unwrap() {
            self.handle(message).unwrap();
        }
    }

    /// Pumps until `done` holds, failing after five seconds.
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            self.pump(Duration::from_millis(20));
        }
    }

    /// Pumps for `time` to catch anything (that should not be) sent.
    fn settle(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.pump(Duration::from_millis(20));
        }
    }

    fn handle(&mut self, mut message: crystal_wayland::Message) -> io::Result<()> {
        let (sender, opcode) = (message.sender_id, message.opcode);
        let mut r = Reader::new(&message.body);
        match (sender, opcode) {
            (1, 1) => {
                self.registry = r.uint()?;
                let registry = self.registry;
                for (name, interface, version) in [
                    (1, "wl_compositor", 4),
                    (2, "wl_shm", 1),
                    (3, "xdg_wm_base", 6),
                    (
                        4,
                        "crystal_a11y_provider_v1",
                        protocol::A11Y_PROVIDER_VERSION,
                    ),
                ] {
                    self.conn().send(
                        registry,
                        0,
                        Arguments::new().uint(name).string(interface).uint(version),
                    )?;
                }
            }
            (1, 0) => {
                let callback = r.uint()?;
                self.conn().send(callback, 0, Arguments::new().uint(0))?;
            }
            (s, 0) if s == self.registry => {
                let _name = r.uint()?;
                let interface = r.string()?.to_owned();
                let _version = r.uint()?;
                let id = r.uint()?;
                match interface.as_str() {
                    "wl_compositor" => self.compositor = id,
                    "wl_shm" => {
                        self.shm = id;
                        self.conn().register_fd_event(id, 0, 1);
                    }
                    "xdg_wm_base" => self.wm_base = id,
                    "crystal_a11y_provider_v1" => {
                        self.a11y = id;
                        self.conn()
                            .register_fd_event(id, protocol::A11Y_REQ_SNAPSHOT, 1);
                    }
                    _ => {}
                }
            }
            (s, 0) if s == self.compositor => self.surface = r.uint()?,
            (s, 2) if s == self.wm_base => self.xdg_surface = r.uint()?,
            (s, 1) if s == self.xdg_surface => self.toplevel = r.uint()?,
            (s, 0) if s == self.shm => {
                self.pools.insert(r.uint()?);
            }
            (s, protocol::A11Y_REQ_SNAPSHOT) if s == self.a11y => {
                let serial = r.uint()?;
                let size = r.uint()?;
                let fd = message.fds.pop().expect("snapshot fd");
                self.snapshots.push((serial, File::from(fd), size));
            }
            (s, protocol::A11Y_REQ_CHANGED) if s == self.a11y => self.changed.push(r.uint()?),
            (s, protocol::A11Y_REQ_SET_PRIVATE) if s == self.a11y => self.private.push(r.uint()?),
            (s, protocol::A11Y_REQ_PERFORMED) if s == self.a11y => {
                let serial = r.uint()?;
                let result = r.uint()?;
                self.performed.push((serial, result));
            }
            (s, 1) if s == self.surface => self.attached = Some(r.uint()?),
            (s, 3) if s == self.surface => self.callbacks.push(r.uint()?),
            (s, 6) if s == self.surface => {
                if !self.configured {
                    self.configured = true;
                    let (toplevel, xdg) = (self.toplevel, self.xdg_surface);
                    self.conn()
                        .send(toplevel, 0, Arguments::new().int(320).int(240).array(&[]))?;
                    self.conn().send(xdg, 0, Arguments::new().uint(1))?;
                } else if let Some(buffer) = self.attached.take() {
                    self.commits += 1;
                    self.conn().send(buffer, 0, Arguments::new())?;
                    for callback in std::mem::take(&mut self.callbacks) {
                        self.conn().send(callback, 0, Arguments::new().uint(1))?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn event(&mut self, opcode: u16, args: Arguments) {
        let a11y = self.a11y;
        self.conn().send(a11y, opcode, args).unwrap();
    }

    fn perform(&mut self, serial: u32, surface: u32, node: u64, action: u32, value: &str) -> u32 {
        let generation = self.generation;
        self.perform_at(serial, surface, node, generation, action, value)
    }

    fn perform_at(
        &mut self,
        serial: u32,
        surface: u32,
        node: u64,
        generation: u64,
        action: u32,
        value: &str,
    ) -> u32 {
        self.event(
            protocol::A11Y_EVT_PERFORM,
            Arguments::new()
                .uint(serial)
                .object(surface)
                .uint(node as u32)
                .uint((node >> 32) as u32)
                .uint(generation as u32)
                .uint((generation >> 32) as u32)
                .uint(action)
                .string(value),
        );
        self.until("performed", |m| m.performed.iter().any(|p| p.0 == serial));
        self.performed.iter().find(|p| p.0 == serial).unwrap().1
    }

    fn snapshot(&mut self, serial: u32) -> (A11ySnapshot, Vec<u8>) {
        let surface = self.surface;
        self.event(
            protocol::A11Y_EVT_SNAPSHOT_REQUEST,
            Arguments::new().uint(serial).object(surface),
        );
        self.until("snapshot", |m| m.snapshots.iter().any(|s| s.0 == serial));
        let (_, file, size) = self.snapshots.iter().find(|s| s.0 == serial).unwrap();
        assert!(
            crystal_sys::shm::is_sealed(file).unwrap(),
            "snapshot memfd sealed"
        );
        let bytes = crystal_sys::shm::read_sealed(file, *size as usize, MAX_SNAPSHOT_BYTES)
            .expect("sealed snapshot reads");
        let snapshot = decode(&bytes).expect("valid snapshot");
        self.generation = snapshot.generation;
        (snapshot, bytes)
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[test]
fn provider_answers_only_when_asked_and_never_leaks_secrets() {
    let mut mock = Mock::bind("answers").unwrap();
    let clicks = Arc::new(AtomicU32::new(0));
    let quit = Arc::new(Waker::new().unwrap());
    let poke = Arc::new(Waker::new().unwrap());
    let stats = Arc::new(RunStats::default());
    let socket = mock.path.clone();
    let (app_clicks, app_quit, app_stats, app_poke) =
        (clicks.clone(), quit.clone(), stats.clone(), poke.clone());
    let client = std::thread::spawn(move || {
        let password = TextField::password();
        let _ = password.insert_text(SECRET);
        crystal_ui::run_with_options(
            SurfaceSpec::toplevel("A11y", "crystal.test.a11y", (320, 240)),
            RunOptions {
                wayland_socket: Some(socket),
                scale: Scale::ONE,
                stats: Some(app_stats),
                ..RunOptions::default()
            },
            TestApp {
                clicks: app_clicks,
                password,
                quit: app_quit,
                poke: app_poke,
            },
        )
    });
    let _ = &poke;

    // Nobody asked: no snapshot built, nothing sent.
    mock.until("first frame", |m| m.commits >= 1);
    mock.settle(Duration::from_millis(150));
    assert_eq!(stats.a11y_snapshots(), 0);
    assert!(mock.snapshots.is_empty() && mock.changed.is_empty());
    let wakeups = stats.poll_wakeups();
    mock.settle(Duration::from_millis(300));
    assert_eq!(stats.poll_wakeups(), wakeups, "idle stays idle");

    let (snapshot, bytes) = mock.snapshot(1);
    assert_eq!(stats.a11y_snapshots(), 1);
    assert!(
        !bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()),
        "password text in the snapshot"
    );
    let button = snapshot
        .nodes
        .iter()
        .find(|n| n.label == "Press me")
        .expect("button exported");
    assert_eq!(button.role, Role::Button);
    assert!(button.rect.width > 0, "laid-out rect: {:?}", button.rect);
    let field = snapshot
        .nodes
        .iter()
        .find(|n| n.label == "Password")
        .unwrap();
    assert!(field.states.contains(StateFlags::SECRET) && field.value.is_none());
    let surface = mock.surface;
    let id = |key: &str| WidgetId::from_str(key).0;

    // Activation runs the button's own message; not subscribed, so no
    // `changed` follows the new frame.
    assert_eq!(
        mock.perform(2, surface, id("press"), 1, ""),
        protocol::A11Y_PERFORMED_OK
    );
    mock.until("repaint after click", |m| m.commits >= 2);
    assert_eq!(clicks.load(Ordering::Relaxed), 1);
    mock.settle(Duration::from_millis(100));
    assert!(mock.changed.is_empty());

    // M1: the click rebuilt the tree, so the old generation is refused.
    assert_eq!(
        mock.perform(20, surface, id("press"), 1, ""),
        protocol::A11Y_PERFORMED_REFUSED
    );
    assert_eq!(clicks.load(Ordering::Relaxed), 1);
    mock.snapshot(21);

    // Subscribed: one `changed` for the frame the next click produces.
    mock.event(
        protocol::A11Y_EVT_SUBSCRIBE,
        Arguments::new().object(surface).uint(1),
    );
    assert_eq!(
        mock.perform(3, surface, id("press"), 1, ""),
        protocol::A11Y_PERFORMED_OK
    );
    mock.until("changed after click", |m| !m.changed.is_empty());
    mock.settle(Duration::from_millis(100));
    assert_eq!(mock.changed, [surface]);
    assert_eq!(stats.a11y_changes(), 1);
    assert_eq!(clicks.load(Ordering::Relaxed), 2);
    mock.snapshot(22);

    // Refusals.
    let refused = protocol::A11Y_PERFORMED_REFUSED;
    let unknown = protocol::A11Y_PERFORMED_UNKNOWN;
    assert_eq!(
        mock.perform(4, surface, id("password"), 3, "guess"),
        refused
    );
    assert_eq!(mock.perform(5, surface, id("off"), 1, ""), refused);
    assert_eq!(mock.perform(6, surface, id("press"), 2, ""), refused);
    assert_eq!(mock.perform(7, surface, 0x1234_5678_9abc, 1, ""), unknown);
    assert_eq!(mock.perform(8, surface, id("press"), 99, ""), unknown);
    assert_eq!(mock.perform(9, surface + 1000, id("press"), 1, ""), unknown);
    assert_eq!(clicks.load(Ordering::Relaxed), 2);

    // Unsubscribed again: a change sends nothing.
    mock.event(
        protocol::A11Y_EVT_SUBSCRIBE,
        Arguments::new().object(surface).uint(0),
    );
    mock.snapshot(23);
    let commits = mock.commits;
    assert_eq!(
        mock.perform(10, surface, id("press"), 1, ""),
        protocol::A11Y_PERFORMED_OK
    );
    mock.until("repaint", |m| m.commits > commits);
    mock.settle(Duration::from_millis(100));
    assert_eq!(mock.changed.len(), 1);

    // A request for a surface the app does not have is ignored.
    mock.event(
        protocol::A11Y_EVT_SNAPSHOT_REQUEST,
        Arguments::new().uint(11).object(surface + 1000),
    );
    mock.settle(Duration::from_millis(150));
    assert!(!mock.snapshots.iter().any(|s| s.0 == 11));
    assert_eq!(stats.a11y_snapshots(), 4);
    // A public window never declares itself private.
    assert!(mock.private.is_empty());

    quit.wake();
    client.join().unwrap().unwrap();
}

/// M5: typing into a password field while a consumer subscribes sends no
/// `changed` and leaves the generation as it was, so neither reveals the
/// number or timing of keystrokes.
#[test]
fn typing_a_password_reports_nothing() {
    let mut mock = Mock::bind("typing").unwrap();
    let quit = Arc::new(Waker::new().unwrap());
    let poke = Arc::new(Waker::new().unwrap());
    let stats = Arc::new(RunStats::default());
    let socket = mock.path.clone();
    let (app_quit, app_stats, app_poke) = (quit.clone(), stats.clone(), poke.clone());
    let client = std::thread::spawn(move || {
        crystal_ui::run_with_options(
            SurfaceSpec::toplevel("A11y", "crystal.test.a11y", (320, 240)),
            RunOptions {
                wayland_socket: Some(socket),
                scale: Scale::ONE,
                stats: Some(app_stats),
                ..RunOptions::default()
            },
            TestApp {
                clicks: Arc::new(AtomicU32::new(0)),
                password: TextField::password(),
                quit: app_quit,
                poke: app_poke,
            },
        )
    });
    mock.until("first frame", |m| m.commits >= 1);
    let surface = mock.surface;
    mock.event(
        protocol::A11Y_EVT_SUBSCRIBE,
        Arguments::new().object(surface).uint(1),
    );
    let (before, _) = mock.snapshot(1);
    let commits = mock.commits;
    for _ in 0..12 {
        poke.wake();
        mock.settle(Duration::from_millis(30));
    }
    // The field repainted (bullets), but nothing was reported.
    mock.until("repaints", |m| m.commits > commits);
    mock.settle(Duration::from_millis(100));
    assert!(mock.changed.is_empty(), "changed: {:?}", mock.changed);
    assert_eq!(stats.a11y_changes(), 0);
    let (after, bytes) = mock.snapshot(2);
    assert_eq!(after.generation, before.generation);
    assert!(!bytes.windows(12).any(|w| w == b"xxxxxxxxxxxx"));
    quit.wake();
    client.join().unwrap().unwrap();
}
