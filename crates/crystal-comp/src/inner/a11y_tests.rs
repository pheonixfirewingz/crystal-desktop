//! In-process tests of the accessibility broker over real inner-server
//! connections: apps on socketpairs (`crystal_a11y_provider_v1`) and test
//! consumers on compositor-created connections (`crystal_a11y_consumer_v1`).

use super::*;
use crate::a11y::wire::*;
use crate::a11y::{A11yPolicy, CHANGE_INTERVAL, FLOOD_LIMIT, MAX_PENDING_PER_APP};
use crystal_config::AssistantSettings;
use crystal_wayland::a11y::{
    self as codec, A11yNode, A11ySnapshot, ActionFlags, Rect as NodeRect, Role, StateFlags,
};

const APP: u64 = 7;
const SURFACE: u32 = 10;
const PROVIDER: u32 = 5;
const CONSUMER: u32 = 4;

struct Session {
    shared: ClientShared,
    threads: Vec<std::thread::JoinHandle<io::Result<()>>>,
}

impl Session {
    fn new(policy: A11yPolicy) -> Self {
        let shared = ClientShared {
            bell: Arc::new(Bell::default()),
            surfaces: Arc::default(),
            presentation: Arc::new(AtomicU64::new(0)),
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap: Arc::new(Mutex::new(None)),
            output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::new(Mutex::new(InputHub::default())),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
        };
        {
            let mut hub = shared.a11y.lock().unwrap();
            hub.set_policy(policy, &[]);
            hub.set_reading_latch(Duration::from_millis(50));
        }
        Self {
            shared,
            threads: Vec::new(),
        }
    }

    fn connect(&mut self, client_id: u64, trusted: bool) -> Connection {
        let (server, client) = UnixStream::pair().unwrap();
        let shared = self.shared.clone();
        self.threads.push(std::thread::spawn(move || {
            serve_client(server, client_id, trusted, shared)
        }));
        let connection = Connection::from_stream(client).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        connection
    }

    /// Runs broker work the way `InnerServer` does, then wakes threads.
    fn hub(&self, f: impl FnOnce(&mut A11yHub)) {
        let wake = {
            let mut hub = self.shared.a11y.lock().unwrap();
            f(&mut hub);
            hub.take_wake()
        };
        for client in wake {
            self.shared.bell.ring(client);
        }
        self.shared.bell.ring_clients();
    }

    /// Applies a policy against the current surface list, as `InnerServer`
    /// does.
    fn set_policy(&self, policy: A11yPolicy) {
        let surfaces = self.shared.surfaces.lock().unwrap().clone();
        self.hub(|hub| hub.set_policy(policy, &surfaces));
    }

    /// An app with a provider and one mapped toplevel claiming `app_id`.
    fn app(&mut self, client_id: u64, app_id: &str, title: &str) -> Connection {
        let mut app = self.connect(client_id, false);
        let globals = globals(&mut app);
        bind(&mut app, &globals, "wl_compositor", 4, 4);
        bind(&mut app, &globals, "crystal_a11y_provider_v1", 1, PROVIDER);
        app.send(4, 0, Arguments::new().new_id(SURFACE)).unwrap();
        roundtrip(&mut app, 90);
        self.map(client_id, SURFACE, SurfaceKind::Application, app_id, title);
        app
    }

    fn map(&self, client: u64, surface: u32, kind: SurfaceKind, app_id: &str, title: &str) {
        self.shared
            .surfaces
            .lock()
            .unwrap()
            .push(snapshot_of(client, surface, kind, app_id, title));
        self.hub(|hub| hub.window_mapped(client, surface, kind));
    }

    /// A compositor-created consumer connection that bound its global and
    /// said hello.
    fn consumer(&mut self, kind: ConsumerKind) -> Connection {
        let mut consumer = self.bare_consumer(kind);
        consumer
            .send(
                CONSUMER,
                CONSUMER_REQ_HELLO,
                Arguments::new().uint(kind.wire()),
            )
            .unwrap();
        consumer
    }

    fn bare_consumer(&mut self, kind: ConsumerKind) -> Connection {
        let id = self.shared.a11y.lock().unwrap().register_consumer(kind);
        let mut consumer = self.connect(id, false);
        let globals = globals(&mut consumer);
        bind(
            &mut consumer,
            &globals,
            "crystal_a11y_consumer_v1",
            1,
            CONSUMER,
        );
        consumer.register_fd_event(CONSUMER, CONSUMER_EVT_SNAPSHOT, 1);
        consumer
    }

    fn join_last(&mut self) -> io::Result<()> {
        self.threads.pop().unwrap().join().unwrap()
    }
}

fn snapshot_of(
    client: u64,
    surface: u32,
    kind: SurfaceKind,
    app_id: &str,
    title: &str,
) -> SurfaceSnapshot {
    SurfaceSnapshot {
        client_id: client,
        surface_id: surface,
        width: 40,
        height: 30,
        buffer_size: (40, 30),
        pixels: vec![0; 1200].into(),
        title: title.into(),
        app_id: app_id.into(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: false,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 0,
        y: 0,
        workspace: 0,
        minimized: false,
        kind,
        argb: false,
        glass_regions: Vec::new().into(),
        history: DamageHistory::default(),
        dmabuf: None,
        source_offset: (0, 0),
        pixel_bounds: None,
        client_decorated: false,
        icon: None,
        input_region: None,
        color: None,
        alpha_multiplier: u32::MAX,
        hints: Default::default(),
        anchor: None,
    }
}

fn reader_policy() -> A11yPolicy {
    A11yPolicy {
        screen_reader: true,
        assistant: AssistantSettings::default(),
    }
}

fn agent_policy(allow: &str, act: bool) -> A11yPolicy {
    A11yPolicy {
        screen_reader: true,
        assistant: AssistantSettings {
            enabled: true,
            act,
            allow_apps: vec![allow.into()],
            ..AssistantSettings::default()
        },
    }
}

/// The registry's globals, by interface name.
fn globals(client: &mut Connection) -> HashMap<String, u32> {
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    client.send(1, 0, Arguments::new().new_id(3)).unwrap();
    let mut globals = HashMap::new();
    loop {
        let event = client.receive().unwrap();
        match (event.sender_id, event.opcode) {
            (2, 0) => {
                let mut reader = Reader::new(&event.body);
                let name = reader.uint().unwrap();
                globals.insert(reader.string().unwrap().to_owned(), name);
            }
            (3, 0) => return globals,
            _ => {}
        }
    }
}

fn bind(
    client: &mut Connection,
    globals: &HashMap<String, u32>,
    interface: &str,
    version: u32,
    id: u32,
) {
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(globals[interface])
                .string(interface)
                .uint(version)
                .new_id(id),
        )
        .unwrap();
}

/// Events received until a `wl_display.sync` with callback `id` is done.
fn roundtrip(client: &mut Connection, id: u32) -> Vec<Message> {
    client.send(1, 0, Arguments::new().new_id(id)).unwrap();
    let mut events = Vec::new();
    loop {
        let event = client.receive().unwrap();
        if (event.sender_id, event.opcode) == (id, 0) {
            return events;
        }
        events.push(event);
    }
}

fn next(client: &mut Connection, sender: u32, opcode: u16) -> Message {
    for _ in 0..64 {
        let event = client.receive().unwrap();
        if (event.sender_id, event.opcode) == (sender, opcode) {
            return event;
        }
    }
    panic!("no event {opcode} from object {sender}");
}

/// `window_lo`, `window_hi` for a small window id.
fn win(id: u32) -> [u32; 2] {
    [id, 0]
}

fn subscribe(consumer: &mut Connection, window: u32, on: u32) {
    consumer
        .send(
            CONSUMER,
            CONSUMER_REQ_SUBSCRIBE,
            Arguments::new().uint(window).uint(0).uint(on),
        )
        .unwrap();
}

fn ask_snapshot(consumer: &mut Connection, serial: u32, window: u32) {
    consumer
        .send(
            CONSUMER,
            CONSUMER_REQ_SNAPSHOT,
            Arguments::new().uint(serial).uint(window).uint(0),
        )
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn ask_perform(
    consumer: &mut Connection,
    serial: u32,
    window: u32,
    node: u32,
    generation: u32,
    action: u32,
    value: &str,
) {
    consumer
        .send(
            CONSUMER,
            CONSUMER_REQ_PERFORM,
            Arguments::new()
                .uint(serial)
                .uint(window)
                .uint(0)
                .uint(node)
                .uint(0)
                .uint(generation)
                .uint(0)
                .uint(action)
                .string(value),
        )
        .unwrap();
}

fn uints(message: &Message, count: usize) -> Vec<u32> {
    let mut reader = Reader::new(&message.body);
    (0..count).map(|_| reader.uint().unwrap()).collect()
}

/// The protocol error code a peer was disconnected with.
fn error_code(client: &mut Connection) -> u32 {
    let error = next(client, 1, 0);
    uints(&error, 2)[1]
}

fn node(id: u64, role: Role, label: &str) -> A11yNode {
    A11yNode {
        selection: None,
        id,
        role,
        label: label.into(),
        value: None,
        rect: NodeRect::default(),
        states: StateFlags::NONE,
        actions: ActionFlags::NONE,
        children: Vec::new(),
    }
}

/// A window whose password field carries its text (a malicious or buggy
/// app) and whose message list is private.
fn leaky_tree() -> A11ySnapshot {
    let mut root = node(1, Role::Window, "Mail");
    root.children = vec![1, 2, 4];
    let mut password = node(2, Role::TextField, "Password");
    password.states = StateFlags::SECRET;
    password.value = Some("hunter2".into());
    password.actions = ActionFlags::SET_VALUE.union(ActionFlags::FOCUS);
    let mut inbox = node(3, Role::List, "Inbox");
    inbox.states = StateFlags::PRIVATE;
    inbox.children = vec![3];
    let mut send = node(5, Role::Button, "Send");
    send.actions = ActionFlags::ACTIVATE;
    A11ySnapshot {
        generation: 1,
        truncated: false,
        nodes: vec![
            root,
            password,
            inbox,
            node(4, Role::ListItem, "Dinner at 8, love M."),
            send,
        ],
    }
}

/// Answers the next snapshot request with `tree` in a sealed memfd.
fn answer_snapshot(app: &mut Connection, tree: &A11ySnapshot) {
    let request = next(app, PROVIDER, PROVIDER_EVT_SNAPSHOT_REQUEST);
    let [serial, surface] = uints(&request, 2)[..] else {
        unreachable!()
    };
    assert_eq!(surface, SURFACE);
    let bytes = codec::encode(tree).unwrap();
    let file = crystal_sys::shm::sealed_memfd("test-tree", &bytes).unwrap();
    app.send_fd(
        PROVIDER,
        PROVIDER_REQ_SNAPSHOT,
        Arguments::new().uint(serial).uint(bytes.len() as u32),
        file.as_fd(),
    )
    .unwrap();
}

fn received_tree(consumer: &mut Connection, serial: u32) -> A11ySnapshot {
    let mut event = next(consumer, CONSUMER, CONSUMER_EVT_SNAPSHOT);
    let [got, size] = uints(&event, 2)[..] else {
        unreachable!()
    };
    assert_eq!(got, serial);
    let file = File::from(event.fds.pop().expect("snapshot fd"));
    // The consumer gets a fresh sealed memfd, never the app's.
    let bytes = crystal_sys::shm::read_sealed(&file, size as usize, 1 << 20).unwrap();
    codec::decode(&bytes).unwrap()
}

fn result(consumer: &mut Connection) -> (u32, u32) {
    let event = next(consumer, CONSUMER, CONSUMER_EVT_RESULT);
    let values = uints(&event, 2);
    (values[0], values[1])
}

#[test]
fn consumer_global_is_only_on_consumer_connections() {
    let mut session = Session::new(reader_policy());
    let mut public = session.connect(APP, false);
    let names = globals(&mut public);
    assert!(names.contains_key("crystal_a11y_provider_v1"));
    assert!(!names.contains_key("crystal_a11y_consumer_v1"));
    assert!(!names.contains_key("crystal_shell_v1"));
    let mut shell = session.connect(SHELL_CLIENT, true);
    let names = globals(&mut shell);
    assert!(names.contains_key("crystal_shell_v1"));
    assert!(!names.contains_key("crystal_a11y_consumer_v1"));
    let id = session
        .shared
        .a11y
        .lock()
        .unwrap()
        .register_consumer(ConsumerKind::ScreenReader);
    let mut consumer = session.connect(id, false);
    assert!(globals(&mut consumer).contains_key("crystal_a11y_consumer_v1"));
    // Binding it by its number from the public socket is refused.
    public
        .send(
            2,
            0,
            Arguments::new()
                .uint(GLOBAL_A11Y_CONSUMER)
                .string("crystal_a11y_consumer_v1")
                .uint(1)
                .new_id(9),
        )
        .unwrap();
    let public_thread = session.threads.remove(0);
    assert!(public_thread.join().unwrap().is_err());
}

/// The argument lists of every message, as the XML declares them, match
/// what the compositor and crystal-ui read and write (64-bit window ids,
/// generations on perform, set_private).
#[test]
fn protocol_arguments_match_the_xml() {
    let xml = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols/crystal_a11y_v1.xml"),
    )
    .unwrap();
    let args = |interface: &str, kind: &str, name: &str| -> Vec<String> {
        let start = xml
            .find(&format!("<interface name=\"{interface}\""))
            .unwrap();
        let body = &xml[start..];
        let body = &body[..body.find("</interface>").unwrap()];
        let open = format!("<{kind} name=\"{name}\"");
        let at = body
            .find(&open)
            .unwrap_or_else(|| panic!("{interface}.{name}"));
        let message = &body[at..];
        let message = &message[..message.find(&format!("</{kind}>")).unwrap_or(message.len())];
        message
            .split("<arg name=\"")
            .skip(1)
            .map(|arg| arg[..arg.find('"').unwrap()].to_owned())
            .collect()
    };
    let p = "crystal_a11y_provider_v1";
    let c = "crystal_a11y_consumer_v1";
    assert_eq!(
        args(p, "event", "perform"),
        [
            "serial",
            "surface",
            "node_lo",
            "node_hi",
            "generation_lo",
            "generation_hi",
            "action",
            "value"
        ]
    );
    assert_eq!(args(p, "request", "set_private"), ["surface"]);
    assert_eq!(
        args(c, "request", "subscribe"),
        ["window_lo", "window_hi", "on"]
    );
    assert_eq!(
        args(c, "request", "snapshot"),
        ["serial", "window_lo", "window_hi"]
    );
    assert_eq!(
        args(c, "request", "perform"),
        [
            "serial",
            "window_lo",
            "window_hi",
            "node_lo",
            "node_hi",
            "generation_lo",
            "generation_hi",
            "action",
            "value"
        ]
    );
    assert_eq!(
        args(c, "event", "window"),
        [
            "window_lo",
            "window_hi",
            "app_id",
            "title",
            "trusted",
            "focused"
        ]
    );
    for event in ["window_removed", "focus", "changed"] {
        assert_eq!(
            args(c, "event", event),
            ["window_lo", "window_hi"],
            "{event}"
        );
    }
    assert_eq!(
        args(c, "event", "denied"),
        ["window_lo", "window_hi", "reason"]
    );
    assert_eq!(args(c, "event", "command"), ["command"]);
    // Opcodes follow the order of the XML.
    let names = |kind: &str| -> Vec<String> {
        let start = xml.find(&format!("<interface name=\"{c}\"")).unwrap();
        let body = &xml[start..];
        let body = &body[..body.find("</interface>").unwrap()];
        body.split(&format!("<{kind} name=\""))
            .skip(1)
            .map(|rest| rest[..rest.find('"').unwrap()].to_owned())
            .collect()
    };
    let wire = |table: &[(u16, &str)]| -> Vec<String> {
        table.iter().map(|(_, name)| (*name).to_owned()).collect()
    };
    assert_eq!(names("event"), wire(CONSUMER_EVENTS));
    assert_eq!(names("request"), wire(CONSUMER_REQUESTS));
}

#[test]
fn hello_must_come_first_once_and_match_the_spawned_kind() {
    let mut session = Session::new(reader_policy());
    // Nothing is sent before hello, and other requests are errors.
    let mut early = session.bare_consumer(ConsumerKind::ScreenReader);
    assert!(
        roundtrip(&mut early, 50)
            .iter()
            .all(|event| event.sender_id != CONSUMER)
    );
    subscribe(&mut early, 1, 1);
    assert_eq!(error_code(&mut early), CONSUMER_ERROR_NO_HELLO);
    assert!(session.join_last().is_err());

    // A screen reader connection cannot claim to be the agent, or back.
    let mut liar = session.bare_consumer(ConsumerKind::ScreenReader);
    liar.send(
        CONSUMER,
        CONSUMER_REQ_HELLO,
        Arguments::new().uint(ConsumerKind::Agent.wire()),
    )
    .unwrap();
    assert_eq!(error_code(&mut liar), CONSUMER_ERROR_KIND_MISMATCH);
    assert!(session.join_last().is_err());

    let mut twice = session.consumer(ConsumerKind::Agent);
    twice
        .send(
            CONSUMER,
            CONSUMER_REQ_HELLO,
            Arguments::new().uint(ConsumerKind::Agent.wire()),
        )
        .unwrap();
    assert_eq!(error_code(&mut twice), CONSUMER_ERROR_NO_HELLO);
    assert!(session.join_last().is_err());

    // Out-of-range actions and stray values are errors too.
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    ask_perform(&mut reader, 1, 1, 0, 0, 99, "");
    assert_eq!(error_code(&mut reader), CONSUMER_ERROR_BAD_ACTION);
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    ask_perform(&mut reader, 1, 1, 0, 0, 1, "text for an activate");
    assert_eq!(error_code(&mut reader), CONSUMER_ERROR_BAD_VALUE);
}

#[test]
fn window_identity_comes_from_the_compositor() {
    let mut session = Session::new(agent_policy("org.example.Other", true));
    // Claims a Crystal app id and smuggles a bidi override and a zero-width
    // space into its title.
    let _app = session.app(APP, "crystal.onyx", "Bank\u{202E}lani\u{200B}giro");
    let mut shell = session.connect(SHELL_CLIENT, true);
    roundtrip(&mut shell, 40);
    session.map(
        SHELL_CLIENT,
        20,
        SurfaceKind::Panel,
        "crystal.shell",
        "Taskbar",
    );
    assert_eq!(
        session.shared.a11y.lock().unwrap().crystal_app(APP),
        Some(false)
    );
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    let mut windows = HashMap::new();
    for _ in 0..2 {
        let event = next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW);
        let mut r = Reader::new(&event.body);
        let id = a11y::wire::join(r.uint().unwrap(), r.uint().unwrap());
        let app_id = r.string().unwrap().to_owned();
        let title = r.string().unwrap().to_owned();
        windows.insert(id, (app_id, title, r.uint().unwrap()));
    }
    assert_eq!(
        windows[&1],
        ("crystal.onyx".into(), "Banklanigiro".into(), 0)
    );
    assert_eq!(windows[&2], ("crystal.shell".into(), "Taskbar".into(), 1));

    // Its app_id does not make it a Crystal app: the agent sees nothing, and
    // the hidden window answers like a missing one (no denied, no reason).
    let mut agent = session.consumer(ConsumerKind::Agent);
    let events = roundtrip(&mut agent, 50);
    assert!(
        events
            .iter()
            .all(|event| event.opcode != CONSUMER_EVT_WINDOW || event.sender_id != CONSUMER)
    );
    for (serial, window) in [(3, 1), (4, 2), (5, 77)] {
        ask_snapshot(&mut agent, serial, window);
        let event = next(&mut agent, CONSUMER, CONSUMER_EVT_RESULT);
        assert_eq!(uints(&event, 2), [serial, OUTCOME_UNKNOWN]);
    }
    assert!(
        roundtrip(&mut agent, 51)
            .iter()
            .all(|e| e.opcode != CONSUMER_EVT_DENIED)
    );

    // The compositor derives crystal_app from the peer's executable: this
    // in-process client runs the test binary, so it counts when the
    // compositor's directory is the test binary's, and only then.
    let mut session = Session::new(reader_policy());
    let own = crate::a11y::own_directory();
    session.hub(|hub| hub.set_crystal_dir(own.clone()));
    let _sibling = session.app(APP, "org.example.Anything", "Anything");
    assert_eq!(
        session.shared.a11y.lock().unwrap().crystal_app(APP),
        Some(true)
    );
    session.hub(|hub| hub.set_crystal_dir(Some("/nonexistent/crystal".into())));
    let _stranger = session.app(APP + 1, "crystal.onyx", "Onyx");
    assert_eq!(
        session.shared.a11y.lock().unwrap().crystal_app(APP + 1),
        Some(false)
    );
    // H1: without the development override, a sibling that is not a
    // root-owned install is no Crystal app.
    if crystal_sys::process::user_id() != 0 {
        session.hub(|hub| {
            hub.set_crystal_dir(own);
            hub.set_insecure_install(false);
        });
        let _unowned = session.app(APP + 2, "crystal.onyx", "Onyx");
        assert_eq!(
            session.shared.a11y.lock().unwrap().crystal_app(APP + 2),
            Some(false)
        );
    }
}

#[test]
fn nothing_is_served_while_locked_or_blanked() {
    let mut session = Session::new(reader_policy());
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW);
    subscribe(&mut reader, 1, 1);
    assert_eq!(
        uints(&next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE), 2),
        [SURFACE, 1]
    );
    for (locked, active) in [(true, true), (false, false)] {
        session.hub(|hub| hub.set_gate(locked, active));
        // The window disappears from the consumer's view.
        assert_eq!(
            uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW_REMOVED), 2),
            win(1)
        );
        if locked {
            // The subscription ended, and the app is told.
            let denied = next(&mut reader, CONSUMER, CONSUMER_EVT_DENIED);
            assert_eq!(uints(&denied, 3), [1, 0, REASON_LOCKED]);
            assert_eq!(
                uints(&next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE), 2),
                [SURFACE, 0]
            );
        }
        ask_snapshot(&mut reader, 8, 1);
        assert_eq!(result(&mut reader), (8, OUTCOME_UNKNOWN));
        session.hub(|hub| hub.set_gate(false, true));
        next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW);
    }
    // The app was never asked for anything while the gate was closed.
    assert!(
        roundtrip(&mut app, 91)
            .iter()
            .all(|e| e.opcode != PROVIDER_EVT_SNAPSHOT_REQUEST)
    );
}

#[test]
fn the_agent_is_denied_by_default() {
    let mut session = Session::new(reader_policy());
    let _app = session.app(APP, "org.example.Mail", "Mail");
    let mut agent = session.consumer(ConsumerKind::Agent);
    assert!(
        roundtrip(&mut agent, 50)
            .iter()
            .all(|e| e.opcode != CONSUMER_EVT_WINDOW)
    );
    subscribe(&mut agent, 1, 1);
    let removed = next(&mut agent, CONSUMER, CONSUMER_EVT_WINDOW_REMOVED);
    assert_eq!(uints(&removed, 2), win(1));
}

#[test]
fn secret_values_never_reach_consumers_and_the_agent_loses_private_subtrees() {
    let mut session = Session::new(agent_policy("org.example.Mail", true));
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    ask_snapshot(&mut reader, 1, 1);
    answer_snapshot(&mut app, &leaky_tree());
    let tree = received_tree(&mut reader, 1);
    let password = tree.nodes.iter().find(|n| n.label == "Password").unwrap();
    assert_eq!(password.value, None);
    assert!(!password.actions.contains(ActionFlags::SET_VALUE));
    assert!(password.actions.contains(ActionFlags::FOCUS));
    // The screen reader may read private content.
    assert!(tree.nodes.iter().any(|n| n.label == "Dinner at 8, love M."));

    let mut agent = session.consumer(ConsumerKind::Agent);
    ask_snapshot(&mut agent, 2, 1);
    answer_snapshot(&mut app, &leaky_tree());
    let tree = received_tree(&mut agent, 2);
    assert!(tree.nodes.iter().all(|n| n.value.is_none()));
    assert!(tree.nodes.iter().all(|n| !n.label.contains("Dinner")));
    // M4: no focus action for the agent.
    assert!(
        tree.nodes
            .iter()
            .all(|n| !n.actions.contains(ActionFlags::FOCUS))
    );
    let private = tree.nodes.iter().find(|n| n.id == 3).unwrap();
    assert_eq!(private.label, codec::PRIVATE_LABEL);
    assert!(private.children.is_empty());

    // The agent may act only on what the snapshot offered, never on a
    // secret node; the action reaches the app as its own event, with the
    // snapshot's generation.
    ask_perform(&mut agent, 3, 1, 2, 1, 3, "guess");
    assert_eq!(result(&mut agent), (3, OUTCOME_DENIED));
    ask_perform(&mut agent, 4, 1, 2, 1, 4, "");
    assert_eq!(result(&mut agent), (4, OUTCOME_DENIED));
    // M1: another generation is refused before the app sees it.
    ask_perform(&mut agent, 5, 1, 5, 2, 1, "");
    assert_eq!(result(&mut agent), (5, OUTCOME_REFUSED));
    ask_perform(&mut agent, 6, 1, 5, 1, 1, "");
    let event = next(&mut app, PROVIDER, PROVIDER_EVT_PERFORM);
    let mut r = Reader::new(&event.body);
    let serial = r.uint().unwrap();
    let fields: Vec<u32> = (0..6).map(|_| r.uint().unwrap()).collect();
    assert_eq!(fields, [SURFACE, 5, 0, 1, 0, 1]);
    app.send(
        PROVIDER,
        PROVIDER_REQ_PERFORMED,
        Arguments::new().uint(serial).uint(PERFORMED_OK),
    )
    .unwrap();
    assert_eq!(result(&mut agent), (6, OUTCOME_OK));
}

/// L2: a surface declared private before its first commit is never listed
/// to the agent; the screen reader still sees it.
#[test]
fn surfaces_declared_private_never_reach_the_agent() {
    let mut session = Session::new(agent_policy("org.example.Vault", true));
    let mut app = session.connect(APP, false);
    let names = globals(&mut app);
    bind(&mut app, &names, "wl_compositor", 4, 4);
    bind(&mut app, &names, "crystal_a11y_provider_v1", 1, PROVIDER);
    app.send(4, 0, Arguments::new().new_id(SURFACE)).unwrap();
    app.send(
        PROVIDER,
        PROVIDER_REQ_SET_PRIVATE,
        Arguments::new().object(SURFACE),
    )
    .unwrap();
    roundtrip(&mut app, 90);
    session.map(
        APP,
        SURFACE,
        SurfaceKind::Application,
        "org.example.Vault",
        "Vault",
    );
    let mut agent = session.consumer(ConsumerKind::Agent);
    assert!(
        roundtrip(&mut agent, 50)
            .iter()
            .all(|e| e.opcode != CONSUMER_EVT_WINDOW)
    );
    ask_snapshot(&mut agent, 1, 1);
    assert_eq!(result(&mut agent), (1, OUTCOME_UNKNOWN));
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW);
    // set_private must name one of the app's own surfaces.
    app.send(
        PROVIDER,
        PROVIDER_REQ_SET_PRIVATE,
        Arguments::new().object(999),
    )
    .unwrap();
    assert!((0..64).any(|_| app.receive().is_err()));
}

#[test]
fn unsealed_and_oversized_snapshots_are_protocol_errors() {
    for unsealed in [true, false] {
        let mut session = Session::new(reader_policy());
        let mut app = session.app(APP, "org.example.Mail", "Mail");
        let mut reader = session.consumer(ConsumerKind::ScreenReader);
        ask_snapshot(&mut reader, 1, 1);
        let request = next(&mut app, PROVIDER, PROVIDER_EVT_SNAPSHOT_REQUEST);
        let serial = uints(&request, 1)[0];
        let bytes = codec::encode(&leaky_tree()).unwrap();
        let (file, size, code) = if unsealed {
            // Still writable by the app after the compositor checked it.
            let file = crystal_sys::shm::sealable_memfd("unsealed").unwrap();
            crystal_sys::fs::FileExt::write_all_at(&file, &bytes, 0).unwrap();
            (file, bytes.len() as u32, PROVIDER_ERROR_UNSEALED)
        } else {
            let file = crystal_sys::shm::sealed_memfd("big", &bytes).unwrap();
            (file, (1 << 20) + 1, PROVIDER_ERROR_TOO_LARGE)
        };
        app.send_fd(
            PROVIDER,
            PROVIDER_REQ_SNAPSHOT,
            Arguments::new().uint(serial).uint(size),
            file.as_fd(),
        )
        .unwrap();
        assert_eq!(error_code(&mut app), code);
        assert_eq!(result(&mut reader), (1, OUTCOME_INVALID));
        // The consumer and the rest of the session carry on.
        roundtrip(&mut reader, 70);
    }
}

#[test]
fn malformed_snapshots_fail_the_request_and_the_session_survives() {
    let mut session = Session::new(reader_policy());
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    let mut malformed = codec::encode(&leaky_tree()).unwrap();
    malformed.truncate(malformed.len() - 3);
    ask_snapshot(&mut reader, 1, 1);
    let request = next(&mut app, PROVIDER, PROVIDER_EVT_SNAPSHOT_REQUEST);
    let file = crystal_sys::shm::sealed_memfd("bad", &malformed).unwrap();
    app.send_fd(
        PROVIDER,
        PROVIDER_REQ_SNAPSHOT,
        Arguments::new()
            .uint(uints(&request, 1)[0])
            .uint(malformed.len() as u32),
        file.as_fd(),
    )
    .unwrap();
    assert_eq!(result(&mut reader), (1, OUTCOME_INVALID));
    // Not a protocol error: the same app answers the next request.
    ask_snapshot(&mut reader, 2, 1);
    answer_snapshot(&mut app, &leaky_tree());
    assert_eq!(received_tree(&mut reader, 2).nodes.len(), 5);
}

#[test]
fn answers_to_serials_never_asked_are_protocol_errors() {
    let mut session = Session::new(reader_policy());
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    app.send(
        PROVIDER,
        PROVIDER_REQ_PERFORMED,
        Arguments::new().uint(12345).uint(PERFORMED_OK),
    )
    .unwrap();
    assert_eq!(error_code(&mut app), PROVIDER_ERROR_BAD_SERIAL);
    assert!(session.join_last().is_err());
}

#[test]
fn change_floods_are_coalesced_then_disconnected() {
    let mut session = Session::new(reader_policy());
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    // Unsubscribed surfaces' changes go nowhere.
    app.send(
        PROVIDER,
        PROVIDER_REQ_CHANGED,
        Arguments::new().object(SURFACE),
    )
    .unwrap();
    roundtrip(&mut app, 91);
    subscribe(&mut reader, 1, 1);
    next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE);
    // A commit (wl_surface.commit) starts a new frame.
    app.send(SURFACE, 6, Arguments::new()).unwrap();
    for _ in 0..3 {
        app.send(
            PROVIDER,
            PROVIDER_REQ_CHANGED,
            Arguments::new().object(SURFACE),
        )
        .unwrap();
    }
    roundtrip(&mut app, 92);
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_CHANGED), 2),
        win(1)
    );
    assert!(
        roundtrip(&mut reader, 60)
            .iter()
            .all(|e| e.opcode != CONSUMER_EVT_CHANGED)
    );
    for _ in 0..FLOOD_LIMIT {
        app.send(
            PROVIDER,
            PROVIDER_REQ_CHANGED,
            Arguments::new().object(SURFACE),
        )
        .unwrap();
    }
    assert_eq!(error_code(&mut app), PROVIDER_ERROR_FLOOD);
    // The flooding app is gone; the consumer is told its window is too.
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW_REMOVED), 2),
        win(1)
    );
}

/// M6: an app committing as fast as it can gets one `changed` forwarded
/// per window per interval; the held one follows on the app thread's
/// deadline, not on another message.
#[test]
fn changes_are_rate_limited_with_a_trailing_one() {
    let mut session = Session::new(reader_policy());
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    subscribe(&mut reader, 1, 1);
    next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE);
    let start = Instant::now();
    for _ in 0..20 {
        app.send(SURFACE, 6, Arguments::new()).unwrap();
        app.send(
            PROVIDER,
            PROVIDER_REQ_CHANGED,
            Arguments::new().object(SURFACE),
        )
        .unwrap();
    }
    roundtrip(&mut app, 92);
    next(&mut reader, CONSUMER, CONSUMER_EVT_CHANGED);
    next(&mut reader, CONSUMER, CONSUMER_EVT_CHANGED);
    let elapsed = start.elapsed();
    assert!(
        elapsed >= CHANGE_INTERVAL,
        "trailing change after {elapsed:?}"
    );
    // Nothing else follows: twenty commits, two changes.
    assert!(
        roundtrip(&mut reader, 61)
            .iter()
            .all(|e| e.opcode != CONSUMER_EVT_CHANGED)
    );
}

#[test]
fn pending_requests_are_bounded_and_time_out_only_while_pending() {
    let mut session = Session::new(reader_policy());
    session.hub(|hub| hub.set_timeout(Duration::from_millis(100)));
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    for serial in 0..=MAX_PENDING_PER_APP as u32 {
        ask_snapshot(&mut reader, serial, 1);
    }
    assert_eq!(
        result(&mut reader),
        (MAX_PENDING_PER_APP as u32, OUTCOME_BUSY)
    );
    let consumer_id = *session
        .shared
        .a11y
        .lock()
        .unwrap()
        .consumers_for_test()
        .first()
        .unwrap();
    assert!(
        session
            .shared
            .a11y
            .lock()
            .unwrap()
            .next_deadline(consumer_id)
            .is_some()
    );
    // The app never answers: the consumer thread's deadline fires.
    let mut timed_out = HashSet::new();
    while timed_out.len() < MAX_PENDING_PER_APP {
        let (serial, outcome) = result(&mut reader);
        assert_eq!(outcome, OUTCOME_TIMEOUT);
        timed_out.insert(serial);
    }
    assert_eq!(
        session
            .shared
            .a11y
            .lock()
            .unwrap()
            .next_deadline(consumer_id),
        None
    );
    // A late answer is dropped quietly.
    let request = next(&mut app, PROVIDER, PROVIDER_EVT_SNAPSHOT_REQUEST);
    let bytes = codec::encode(&leaky_tree()).unwrap();
    let file = crystal_sys::shm::sealed_memfd("late", &bytes).unwrap();
    app.send_fd(
        PROVIDER,
        PROVIDER_REQ_SNAPSHOT,
        Arguments::new()
            .uint(uints(&request, 1)[0])
            .uint(bytes.len() as u32),
        file.as_fd(),
    )
    .unwrap();
    roundtrip(&mut app, 93);
}

/// M3: a snapshot answered at once still turns the indicator on, and it
/// stays on for the latch; the shell's thread turns it off on its own
/// deadline.
#[test]
fn one_off_reads_keep_the_reading_indicator_on() {
    let mut session = Session::new(reader_policy());
    let latch = Duration::from_millis(300);
    session.hub(|hub| hub.set_reading_latch(latch));
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut shell = session.connect(SHELL_CLIENT, true);
    let names = globals(&mut shell);
    bind(&mut shell, &names, "crystal_shell_v1", 1, 9);
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    let start = Instant::now();
    ask_snapshot(&mut reader, 1, 1);
    answer_snapshot(&mut app, &leaky_tree());
    received_tree(&mut reader, 1);
    let on = next(&mut shell, 9, protocol::SHELL_EVT_A11Y_READING);
    assert_eq!(uints(&on, 2), [1, ConsumerKind::ScreenReader.reading_bit()]);
    let off = next(&mut shell, 9, protocol::SHELL_EVT_A11Y_READING);
    assert_eq!(uints(&off, 2), [0, 0]);
    assert!(start.elapsed() >= latch, "off after {:?}", start.elapsed());
}

#[test]
fn disconnecting_or_switching_off_a_consumer_ends_its_subscriptions() {
    let mut session = Session::new(reader_policy());
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut shell = session.connect(SHELL_CLIENT, true);
    let names = globals(&mut shell);
    bind(&mut shell, &names, "crystal_shell_v1", 1, 9);
    let reading =
        |shell: &mut Connection| uints(&next(shell, 9, protocol::SHELL_EVT_A11Y_READING), 2);

    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    subscribe(&mut reader, 1, 1);
    assert_eq!(
        uints(&next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE), 2),
        [SURFACE, 1]
    );
    // I8: the shell, not the app, learns that a window is being read.
    assert_eq!(
        reading(&mut shell),
        [1, ConsumerKind::ScreenReader.reading_bit()]
    );
    subscribe(&mut reader, 1, 0);
    assert_eq!(
        uints(&next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE), 2),
        [SURFACE, 0]
    );
    // Off once the latch runs out.
    assert_eq!(reading(&mut shell), [0, 0]);

    subscribe(&mut reader, 1, 1);
    next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE);
    assert_eq!(reading(&mut shell), [1, 1]);
    drop(reader);
    assert_eq!(
        uints(&next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE), 2),
        [SURFACE, 0]
    );
    assert_eq!(reading(&mut shell), [0, 0]);

    // Switching the agent off disconnects it at once. A connected agent
    // receives the window list, so it reads from hello on.
    session.set_policy(agent_policy("org.example.Mail", false));
    let mut agent = session.consumer(ConsumerKind::Agent);
    assert_eq!(reading(&mut shell), [1, ConsumerKind::Agent.reading_bit()]);
    subscribe(&mut agent, 1, 1);
    next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE);
    session.hub(|hub| hub.close_consumers(ConsumerKind::Agent));
    assert_eq!(
        uints(&next(&mut app, PROVIDER, PROVIDER_EVT_SUBSCRIBE), 2),
        [SURFACE, 0]
    );
    assert_eq!(reading(&mut shell), [0, 0]);
    assert!(session.join_last().is_ok());
    // Whatever was already queued, the connection ends.
    assert!((0..64).any(|_| agent.receive().is_err()));
}
