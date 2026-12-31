//! In-process tests of the accessibility broker over real inner-server
//! connections: apps on socketpairs (`crystal_a11y_provider_v1`) and test
//! consumers on compositor-created connections (`crystal_a11y_consumer_v1`).

use super::*;
use crate::a11y::wire::*;
use crate::a11y::{A11yPolicy, CHANGE_INTERVAL, FLOOD_LIMIT, MAX_PENDING_PER_APP};
use crate::sync::Locked;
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
            keymap: Arc::new(Mutex::new(None)),
            output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::new(Mutex::new(InputHub::default())),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
            sandbox: Arc::default(),
            pending_clients: Arc::default(),
        };
        {
            let mut hub = shared.a11y.locked();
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
            let mut hub = self.shared.a11y.locked();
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
        let surfaces = self.shared.surfaces.locked().clone();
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
            .locked()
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
        let id = {
            let mut hub = self.shared.a11y.locked();
            let id = hub.register_consumer(kind);
            // Sessions here stand for ones the person allowed control.
            if kind == ConsumerKind::Agent {
                hub.grant_for_test(id, crate::a11y::Grant::Control);
            }
            id
        };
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
        buffer_transform: crate::desktop::BufferTransform::NORMAL,
        pixel_bounds: None,
        packed: None,
        client_decorated: false,
        icon: None,
        input_region: None,
        color: None,
        alpha_multiplier: u32::MAX,
        hints: Default::default(),
        jelly: Default::default(),
        anchor: None,
    }
}

fn reader_policy() -> A11yPolicy {
    A11yPolicy {
        screen_reader: true,
        assistant: AssistantSettings::default(),
    }
}

/// The AI connection on, with `deny` left out of its reach.
fn agent_policy(deny: &[&str], act: bool) -> A11yPolicy {
    A11yPolicy {
        screen_reader: true,
        assistant: AssistantSettings {
            enabled: true,
            act,
            deny_apps: deny.iter().map(|&app| app.into()).collect(),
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
        .locked()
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
    assert_eq!(
        args(c, "request", "press_key"),
        ["serial", "window_lo", "window_hi", "modifiers", "key"]
    );
    assert_eq!(
        args(c, "request", "manage_window"),
        ["serial", "window_lo", "window_hi", "op", "arg"]
    );
    assert_eq!(
        args(c, "request", "switch_workspace"),
        ["serial", "workspace"]
    );
    assert_eq!(
        args(c, "request", "type_text"),
        ["serial", "window_lo", "window_hi", "text"]
    );
    assert_eq!(
        args(c, "request", "pointer"),
        [
            "serial",
            "window_lo",
            "window_hi",
            "x",
            "y",
            "button",
            "clicks"
        ]
    );
    assert_eq!(
        args(c, "request", "scroll"),
        ["serial", "window_lo", "window_hi", "x", "y", "dx", "dy"]
    );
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
    let mut session = Session::new(agent_policy(&["crystal.onyx"], true));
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

    // The agent's deny list matches the app_id the compositor holds: it sees
    // only the shell, and the denied window answers like a missing one (no
    // denied, no reason).
    let mut agent = session.consumer(ConsumerKind::Agent);
    let listed: Vec<u64> = roundtrip(&mut agent, 50)
        .iter()
        .filter(|event| event.opcode == CONSUMER_EVT_WINDOW && event.sender_id == CONSUMER)
        .map(|event| {
            let mut r = Reader::new(&event.body);
            a11y::wire::join(r.uint().unwrap(), r.uint().unwrap())
        })
        .collect();
    assert_eq!(listed, [2]);
    for (serial, window) in [(3, 1), (5, 77)] {
        ask_snapshot(&mut agent, serial, window);
        let event = next(&mut agent, CONSUMER, CONSUMER_EVT_RESULT);
        assert_eq!(uints(&event, 2), [serial, OUTCOME_UNKNOWN]);
    }
    assert!(
        roundtrip(&mut agent, 51)
            .iter()
            .all(|e| e.opcode != CONSUMER_EVT_DENIED)
    );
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
fn secret_values_never_reach_consumers_and_the_agent_loses_private_subtrees() {
    let mut session = Session::new(agent_policy(&[], true));
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    ask_snapshot(&mut reader, 1, 1);
    answer_snapshot(&mut app, &leaky_tree());
    let tree = received_tree(&mut reader, 1);
    let password = tree.nodes.iter().find(|n| n.label == "Password").unwrap();
    // A password field is written, never read.
    assert_eq!(password.value, None);
    assert!(password.actions.contains(ActionFlags::SET_VALUE));
    assert!(password.actions.contains(ActionFlags::FOCUS));
    // The screen reader may read private content.
    assert!(tree.nodes.iter().any(|n| n.label == "Dinner at 8, love M."));

    let mut agent = session.consumer(ConsumerKind::Agent);
    ask_snapshot(&mut agent, 2, 1);
    answer_snapshot(&mut app, &leaky_tree());
    let tree = received_tree(&mut agent, 2);
    assert!(tree.nodes.iter().all(|n| n.value.is_none()));
    assert!(tree.nodes.iter().all(|n| !n.label.contains("Dinner")));
    // M4: the agent may focus and fill the password field, never read it.
    let password = tree.nodes.iter().find(|n| n.label == "Password").unwrap();
    assert_eq!(password.value, None);
    assert!(
        password
            .actions
            .contains(ActionFlags::SET_VALUE.union(ActionFlags::FOCUS))
    );
    let private = tree.nodes.iter().find(|n| n.id == 3).unwrap();
    assert_eq!(private.label, codec::PRIVATE_LABEL);
    assert!(private.children.is_empty());

    // The agent may act only on what the snapshot offered; the action
    // reaches the app as its own event, with the snapshot's generation. It
    // fills the password field (written, never read back).
    ask_perform(&mut agent, 3, 1, 2, 1, 3, "correct horse");
    let event = next(&mut app, PROVIDER, PROVIDER_EVT_PERFORM);
    let mut r = Reader::new(&event.body);
    let serial = r.uint().unwrap();
    let fields: Vec<u32> = (0..6).map(|_| r.uint().unwrap()).collect();
    assert_eq!(fields, [SURFACE, 2, 0, 1, 0, 3]);
    assert_eq!(r.string().unwrap(), "correct horse");
    app.send(
        PROVIDER,
        PROVIDER_REQ_PERFORMED,
        Arguments::new().uint(serial).uint(PERFORMED_OK),
    )
    .unwrap();
    assert_eq!(result(&mut agent), (3, OUTCOME_OK));
    // Nothing the private subtree offered is the agent's.
    ask_perform(&mut agent, 4, 1, 4, 1, 1, "");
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
    let mut session = Session::new(agent_policy(&[], true));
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
fn provider_snapshot_and_serial_error_handling() {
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

    // Malformed snapshots fail the request without disconnecting the app.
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

    // Answers to serials never asked are protocol errors.
    app.send(
        PROVIDER,
        PROVIDER_REQ_PERFORMED,
        Arguments::new().uint(12345).uint(PERFORMED_OK),
    )
    .unwrap();
    assert_eq!(error_code(&mut app), PROVIDER_ERROR_BAD_SERIAL);
    assert!(session.threads.remove(0).join().unwrap().is_err());
}

/// M6: changes are rate-limited with a trailing one, coalesced per commit,
/// and flooding disconnects the provider.
#[test]
fn changes_are_rate_limited_coalesced_and_flood_disconnected() {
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
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_CHANGED), 2),
        win(1)
    );
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_CHANGED), 2),
        win(1)
    );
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
    // Within one commit, multiple changes coalesce; exceeding FLOOD_LIMIT
    // disconnects the app and removes its window.
    app.send(SURFACE, 6, Arguments::new()).unwrap();
    for _ in 0..3 {
        app.send(
            PROVIDER,
            PROVIDER_REQ_CHANGED,
            Arguments::new().object(SURFACE),
        )
        .unwrap();
    }
    roundtrip(&mut app, 93);
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_CHANGED), 2),
        win(1)
    );
    assert!(
        roundtrip(&mut reader, 62)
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
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW_REMOVED), 2),
        win(1)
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
        .locked()
        .consumers_for_test()
        .first()
        .unwrap();
    assert!(
        session
            .shared
            .a11y
            .locked()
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
        session.shared.a11y.locked().next_deadline(consumer_id),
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

/// M3 / I8: one-off reads latch the reading indicator, and disconnecting or
/// switching off a consumer ends its subscriptions and clears the indicator.
#[test]
fn reading_indicator_tracks_snapshots_subscriptions_and_disconnects() {
    let mut session = Session::new(reader_policy());
    let latch = Duration::from_millis(120);
    session.hub(|hub| hub.set_reading_latch(latch));
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let mut shell = session.connect(SHELL_CLIENT, true);
    let names = globals(&mut shell);
    bind(&mut shell, &names, "crystal_shell_v1", 1, 9);
    let reading =
        |shell: &mut Connection| uints(&next(shell, 9, protocol::SHELL_EVT_A11Y_READING), 2);

    // A snapshot answered at once still turns the indicator on for the latch.
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    let start = Instant::now();
    ask_snapshot(&mut reader, 1, 1);
    answer_snapshot(&mut app, &leaky_tree());
    received_tree(&mut reader, 1);
    assert_eq!(
        reading(&mut shell),
        [1, ConsumerKind::ScreenReader.reading_bit()]
    );
    assert_eq!(reading(&mut shell), [0, 0]);
    assert!(start.elapsed() >= latch, "off after {:?}", start.elapsed());

    session.hub(|hub| hub.set_reading_latch(Duration::from_millis(50)));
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
    session.set_policy(agent_policy(&[], false));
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

/// An AI client's `crystal-agent` passes its standard input and output
/// through `crystal_agent_launcher_v1` and waits; the compositor's loop
/// takes the launch, and `ended` tells the caller the session is over. The
/// launcher gets no consumer global and cannot start twice.
#[test]
fn a_launcher_hands_its_pipes_over_and_hears_when_the_session_ends() {
    const LAUNCHER: u32 = 6;
    let mut session = Session::new(reader_policy());
    let mut client = session.connect(APP, false);
    let names = globals(&mut client);
    assert!(!names.contains_key("crystal_a11y_consumer_v1"));
    bind(
        &mut client,
        &names,
        "crystal_agent_launcher_v1",
        1,
        LAUNCHER,
    );
    let (input, _input_peer) = UnixStream::pair().unwrap();
    let (output, _output_peer) = UnixStream::pair().unwrap();
    let fds = [
        crystal_sys::fd::AsFd::as_fd(&input),
        crystal_sys::fd::AsFd::as_fd(&output),
    ];
    client
        .send_fds(LAUNCHER, LAUNCHER_REQ_START, Arguments::new(), &fds)
        .unwrap();
    roundtrip(&mut client, 90);
    let launches: Vec<_> = session
        .shared
        .input
        .locked()
        .agent_launches
        .drain(..)
        .collect();
    assert_eq!(launches.len(), 1);
    assert_eq!((launches[0].client, launches[0].object), (APP, LAUNCHER));
    assert!(!launches[0].requester.is_empty());

    session
        .shared
        .input
        .locked()
        .agent_ended
        .push_back((APP, LAUNCHER, ENDED_REVOKED));
    session.shared.bell.ring(APP);
    let ended = next(&mut client, LAUNCHER, LAUNCHER_EVT_ENDED);
    assert_eq!(uints(&ended, 1), [ENDED_REVOKED]);

    client
        .send_fds(LAUNCHER, LAUNCHER_REQ_START, Arguments::new(), &fds)
        .unwrap();
    let thread = session.threads.remove(0);
    assert!(thread.join().unwrap().is_err());
    // The disconnect ends whatever session the client still had.
    assert!(
        session
            .shared
            .input
            .locked()
            .agent_launchers_gone
            .contains(&(APP, u32::MAX))
    );
}

/// The screen reader's cursor ring follows its window, the curtain and the
/// ring end with the reader, captured keys and touch reach only it, and an
/// agent may use none of these.
#[test]
fn the_reader_draws_its_cursor_and_curtain_and_takes_keys_and_touch() {
    let mut session = Session::new(reader_policy());
    let _app = session.app(APP, "org.example.Editor", "Notes");
    session.shared.surfaces.locked()[0].x = 100;
    session.shared.surfaces.locked()[0].y = 50;
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    let event = next(&mut reader, CONSUMER, CONSUMER_EVT_WINDOW);
    let window = uints(&event, 2);
    let overlay = |session: &Session| {
        let surfaces = session.shared.surfaces.locked().clone();
        session.shared.a11y.locked().reader_overlay(&surfaces, 0)
    };
    let send = |reader: &mut Connection, opcode: u16, args: Arguments| {
        reader.send(CONSUMER, opcode, args).unwrap();
    };
    send(
        &mut reader,
        CONSUMER_REQ_HIGHLIGHT,
        Arguments::new()
            .uint(window[0])
            .uint(window[1])
            .int(4)
            .int(6)
            .uint(20)
            .uint(10),
    );
    send(&mut reader, CONSUMER_REQ_CURTAIN, Arguments::new().uint(1));
    send(
        &mut reader,
        CONSUMER_REQ_CAPTURE_KEYS,
        Arguments::new().uint(1),
    );
    roundtrip(&mut reader, 90);
    assert_eq!(
        overlay(&session),
        crate::a11y::ReaderOverlay {
            highlight: Some((104, 56, 20, 10)),
            curtain: true,
        }
    );

    // Keys and touch reach the reader.
    session.hub(|hub| {
        assert!(hub.reader_capturing());
        hub.reader_key(30, true);
        hub.reader_explore(Some(((APP, SURFACE), 7, 8)), (107, 58));
    });
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_KEY), 2),
        [30, 1]
    );
    assert_eq!(
        uints(&next(&mut reader, CONSUMER, CONSUMER_EVT_EXPLORE), 4),
        [window[0], window[1], 7, 8]
    );
    // A lock ends the capture.
    session.hub(|hub| hub.set_gate(true, true));
    next(&mut reader, CONSUMER, CONSUMER_EVT_KEYS_ENDED);
    session.hub(|hub| {
        assert!(!hub.reader_capturing());
        hub.set_gate(false, true);
    });

    // Switched off, nothing of the reader stays on screen.
    session.set_policy(A11yPolicy {
        screen_reader: false,
        assistant: AssistantSettings::default(),
    });
    assert_eq!(overlay(&session), crate::a11y::ReaderOverlay::default());

    // An agent may neither draw nor take keys.
    session.set_policy(agent_policy(&[], true));
    let mut agent = session.consumer(ConsumerKind::Agent);
    send(&mut agent, CONSUMER_REQ_CURTAIN, Arguments::new().uint(1));
    assert_eq!(error_code(&mut agent), CONSUMER_ERROR_NOT_READER);
}

fn press_key(agent: &mut Connection, serial: u32, window: u32, modifiers: u32, key: u32) {
    agent
        .send(
            CONSUMER,
            CONSUMER_REQ_PRESS_KEY,
            Arguments::new()
                .uint(serial)
                .uint(window)
                .uint(0)
                .uint(modifiers)
                .uint(key),
        )
        .unwrap();
}

/// The agent drives an app with no tree: keys, text, and clicks go to the
/// window it may see and to nothing it may not; only it may send input.
#[test]
fn the_agent_sends_input_only_to_windows_it_may_control() {
    let mut session = Session::new(agent_policy(&["org.example.Vault"], true));
    let _app = session.app(APP, "org.example.Mail", "Mail");
    let mut agent = session.consumer(ConsumerKind::Agent);
    press_key(&mut agent, 1, 1, MOD_CTRL, 31);
    assert_eq!(result(&mut agent), (1, OUTCOME_OK));
    agent
        .send(
            CONSUMER,
            CONSUMER_REQ_POINTER,
            Arguments::new()
                .uint(2)
                .uint(1)
                .uint(0)
                .int(5)
                .int(5)
                .uint(1)
                .uint(1),
        )
        .unwrap();
    assert_eq!(result(&mut agent), (2, OUTCOME_OK));
    // Outside the window: refused.
    agent
        .send(
            CONSUMER,
            CONSUMER_REQ_POINTER,
            Arguments::new()
                .uint(3)
                .uint(1)
                .uint(0)
                .int(500)
                .int(5)
                .uint(1)
                .uint(1),
        )
        .unwrap();
    assert_eq!(result(&mut agent), (3, OUTCOME_REFUSED));
    // A missing window answers unknown.
    press_key(&mut agent, 4, 9, 0, 30);
    assert_eq!(result(&mut agent), (4, OUTCOME_UNKNOWN));

    // Without the control setting: denied.
    session.set_policy(agent_policy(&[], false));
    let mut agent = session.consumer(ConsumerKind::Agent);
    press_key(&mut agent, 5, 1, 0, 30);
    assert_eq!(result(&mut agent), (5, OUTCOME_DENIED));
    // A key out of range ends the connection.
    press_key(&mut agent, 6, 1, 0, 0);
    assert_eq!(error_code(&mut agent), CONSUMER_ERROR_BAD_VALUE);

    // The screen reader has the keyboard already: it may not inject.
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    press_key(&mut reader, 1, 1, 0, 30);
    assert_eq!(error_code(&mut reader), CONSUMER_ERROR_NOT_AGENT);
}

/// What `agent_input::perform` queues for the window's client, and what it
/// refuses.
#[test]
fn agent_input_reaches_only_the_target_window() {
    use super::agent_input::{AgentInput, perform};
    let now = Instant::now();
    let mut hub = InputHub::default();
    let mut surfaces = vec![
        snapshot_of(
            APP,
            SURFACE,
            SurfaceKind::Application,
            "org.example.Mail",
            "Mail",
        ),
        snapshot_of(8, 3, SurfaceKind::Application, "org.example.Other", "Other"),
    ];
    // The other app's window covers the right half of the mail window.
    surfaces[1].x = 20;
    sync_surfaces_into_wm(&mut hub, &surfaces);
    let target = (APP, SURFACE);
    let output = (800, 600);
    let key = AgentInput::Key {
        modifiers: MOD_SHIFT,
        key: 30,
    };
    assert_eq!(
        perform(&mut hub, &mut surfaces, target, key.clone(), output, now),
        OUTCOME_OK
    );
    let queued: Vec<RoutedInput> = hub.queues.remove(&APP).unwrap().into();
    let keys: Vec<_> = queued
        .iter()
        .filter_map(|event| match *event {
            RoutedInput::Key { key, pressed } => Some((key, pressed)),
            RoutedInput::Modifiers { depressed, .. } => Some((depressed + 1000, false)),
            _ => None,
        })
        .collect();
    // Shift held, the key, then the person's real modifiers.
    assert!(
        keys.ends_with(&[(1001, false), (30, true), (30, false), (1000, false)]),
        "{keys:?}"
    );
    // Activation raised the mail window: the whole of it is its own now.
    let click = |x| AgentInput::Pointer {
        x,
        y: 5,
        button: 1,
        clicks: 2,
    };
    assert_eq!(
        perform(&mut hub, &mut surfaces, target, click(30), output, now),
        OUTCOME_OK
    );
    let presses = hub.queues[&APP]
        .iter()
        .filter(|event| matches!(event, RoutedInput::PointerButton { pressed: true, .. }))
        .count();
    assert_eq!(presses, 2);
    assert!(hub.client_buttons.is_empty(), "every press is released");
    // Another window on top refuses the click, and sends it nowhere.
    let index = surfaces.iter().position(|s| s.client_id == 8).unwrap();
    let other = surfaces.remove(index);
    surfaces.push(other);
    sync_surfaces_into_wm(&mut hub, &surfaces);
    hub.queues.clear();
    assert_eq!(
        perform(&mut hub, &mut surfaces, (8, 3), key, output, now),
        OUTCOME_OK
    );
    hub.queues.clear();
    // Raising the mail window again would uncover it; a shell panel or a
    // held button makes the agent wait instead.
    hub.active_panel = Some(protocol::PANEL_MODAL);
    assert_eq!(
        perform(&mut hub, &mut surfaces, target, click(30), output, now),
        OUTCOME_BUSY
    );
    hub.active_panel = None;
    hub.client_buttons.push((8, 0x110));
    assert_eq!(
        perform(&mut hub, &mut surfaces, target, click(30), output, now),
        OUTCOME_BUSY
    );
    hub.client_buttons.clear();
    assert!(hub.queues.values().all(|queue| queue.is_empty()));
    // A shell overlay above the point refuses it.
    let mut overlay = snapshot_of(SHELL_CLIENT, 1, SurfaceKind::Overlay, "crystal.shell", "");
    overlay.width = 800;
    overlay.height = 600;
    surfaces.push(overlay);
    sync_surfaces_into_wm(&mut hub, &surfaces);
    assert_eq!(
        perform(&mut hub, &mut surfaces, target, click(5), output, now),
        OUTCOME_REFUSED
    );
    assert!(
        !hub.queues.contains_key(&SHELL_CLIENT)
            || hub.queues[&SHELL_CLIENT]
                .iter()
                .all(|event| !matches!(event, RoutedInput::PointerButton { .. }))
    );
}

/// The AT-SPI bridge global is offered only to the compositor-attached bridge
/// connection, routes requests for apps without a Crystal provider through
/// the bridge while keeping compositor policy (secrets stripped, `deny_apps`
/// hidden, `no_tree` returned when the bridge has no tree).
#[test]
fn atspi_bridge_serves_non_provider_apps_under_compositor_policy() {
    const BRIDGE: u32 = 8;
    let mut session = Session::new(agent_policy(&["org.example.Denied"], true));

    // Public clients are never offered crystal_a11y_bridge_v1.
    let mut plain_app = session.connect(APP, false);
    let public_globals = globals(&mut plain_app);
    assert!(!public_globals.contains_key("crystal_a11y_bridge_v1"));
    bind(&mut plain_app, &public_globals, "wl_compositor", 4, 4);
    plain_app
        .send(4, 0, Arguments::new().new_id(SURFACE))
        .unwrap();
    roundtrip(&mut plain_app, 90);
    session.map(
        APP,
        SURFACE,
        SurfaceKind::Application,
        "org.example.Foreign",
        "Foreign",
    );
    // A second non-provider app in deny_apps.
    let mut denied_app = session.connect(APP + 1, false);
    let denied_globals = globals(&mut denied_app);
    bind(&mut denied_app, &denied_globals, "wl_compositor", 4, 4);
    denied_app
        .send(4, 0, Arguments::new().new_id(SURFACE))
        .unwrap();
    roundtrip(&mut denied_app, 90);
    session.map(
        APP + 1,
        SURFACE,
        SurfaceKind::Application,
        "org.example.Denied",
        "Denied",
    );

    // Connect the privileged bridge.
    let bridge_id = crate::a11y::next_bridge_client_id();
    session.hub(|hub| hub.bridge_attached(bridge_id));
    let mut bridge = session.connect(bridge_id, false);
    let bridge_globals = globals(&mut bridge);
    bind(
        &mut bridge,
        &bridge_globals,
        "crystal_a11y_bridge_v1",
        BRIDGE_VERSION,
        BRIDGE,
    );
    bridge.register_fd_event(BRIDGE, BRIDGE_EVT_BUS_SOCKET, 1);

    // Bridge receives enabled=1 and the non-provider window.
    let enabled = next(&mut bridge, BRIDGE, BRIDGE_EVT_ENABLED);
    assert_eq!(uints(&enabled, 1), [1]);
    let win_evt = next(&mut bridge, BRIDGE, BRIDGE_EVT_WINDOW);
    let win_id = join(uints(&win_evt, 2)[0], uints(&win_evt, 2)[1]);
    assert_eq!(win_id, 1);

    // Agent sees window 1 ("Foreign"), NOT window 2 ("Denied").
    let mut agent = session.consumer(ConsumerKind::Agent);
    let agent_win = next(&mut agent, CONSUMER, CONSUMER_EVT_WINDOW);
    assert_eq!(uints(&agent_win, 2), win(1));
    ask_snapshot(&mut agent, 1, 2);
    assert_eq!(result(&mut agent), (1, OUTCOME_UNKNOWN));

    // Snapshot for window 1 routes to the bridge; compositor strips secrets
    // and private subtrees before delivering to the agent.
    ask_snapshot(&mut agent, 2, 1);
    let snap_req = next(&mut bridge, BRIDGE, BRIDGE_EVT_SNAPSHOT_REQUEST);
    let req_serial = uints(&snap_req, 3)[0];
    let bytes = codec::encode(&leaky_tree()).unwrap();
    let file = crystal_sys::shm::sealed_memfd("bridge-snap", &bytes).unwrap();
    bridge
        .send_fd(
            BRIDGE,
            BRIDGE_REQ_SNAPSHOT,
            Arguments::new().uint(req_serial).uint(bytes.len() as u32),
            file.as_fd(),
        )
        .unwrap();
    let tree = received_tree(&mut agent, 2);
    // Secret value stripped by compositor even when supplied by the bridge.
    assert!(
        tree.nodes
            .iter()
            .filter(|n| n.states.contains(StateFlags::SECRET))
            .all(|n| n.value.is_none() && n.selection.is_none())
    );

    // Bridge answering no_tree surfaces as OUTCOME_NO_TREE to the consumer.
    ask_snapshot(&mut agent, 3, 1);
    let snap_req2 = next(&mut bridge, BRIDGE, BRIDGE_EVT_SNAPSHOT_REQUEST);
    let req_serial2 = uints(&snap_req2, 3)[0];
    bridge
        .send(
            BRIDGE,
            BRIDGE_REQ_NO_TREE,
            Arguments::new().uint(req_serial2),
        )
        .unwrap();
    assert_eq!(result(&mut agent), (3, OUTCOME_NO_TREE));
}

/// The agent can close, minimize, maximize, restore, fullscreen, and move
/// application windows across workspaces, and switch workspaces; hidden
/// apps answer unknown, read-only sessions answer denied, and screen
/// readers cannot send these requests.
#[test]
fn agent_manages_windows_and_switches_workspaces() {
    let mut session = Session::new(agent_policy(&["org.example.Vault"], true));
    session.shared.input.locked().wm.set_layout_mode(
        LayoutMode::Floating,
        (800, 600),
        (0, 0),
        Instant::now(),
    );
    let mut app = session.connect(APP, false);
    // Give SURFACE an xdg_toplevel so RoutedInput::Close delivers xdg_toplevel.close.
    const WM_BASE: u32 = 20;
    const XDG_SURFACE: u32 = 21;
    const XDG_TOPLEVEL: u32 = 22;
    let app_globals = globals(&mut app);
    bind(&mut app, &app_globals, "wl_compositor", 4, 4);
    bind(
        &mut app,
        &app_globals,
        "crystal_a11y_provider_v1",
        1,
        PROVIDER,
    );
    bind(&mut app, &app_globals, "xdg_wm_base", 1, WM_BASE);
    app.send(4, 0, Arguments::new().new_id(SURFACE)).unwrap();
    app.send(
        WM_BASE,
        2, // get_xdg_surface
        Arguments::new().new_id(XDG_SURFACE).object(SURFACE),
    )
    .unwrap();
    app.send(XDG_SURFACE, 1, Arguments::new().new_id(XDG_TOPLEVEL))
        .unwrap();
    roundtrip(&mut app, 95);
    session.map(
        APP,
        SURFACE,
        SurfaceKind::Application,
        "org.example.Notes",
        "Notes",
    );
    let _denied = session.app(APP + 1, "org.example.Vault", "Vault");
    let mut agent = session.consumer(ConsumerKind::Agent);
    next(&mut agent, CONSUMER, CONSUMER_EVT_WINDOW);

    let manage = |agent: &mut Connection, serial: u32, window: u32, op: u32, arg: u32| {
        agent
            .send(
                CONSUMER,
                CONSUMER_REQ_MANAGE_WINDOW,
                Arguments::new()
                    .uint(serial)
                    .uint(window)
                    .uint(0)
                    .uint(op)
                    .uint(arg),
            )
            .unwrap();
    };

    let app_surface = || {
        session
            .shared
            .surfaces
            .locked()
            .iter()
            .find(|s| s.client_id == APP)
            .cloned()
            .unwrap()
    };

    // Maximize, restore, minimize, move to workspace 3, close.
    manage(&mut agent, 1, 1, WINDOW_OP_MAXIMIZE, 0);
    assert_eq!(result(&mut agent), (1, OUTCOME_OK));
    assert!(app_surface().maximized);

    manage(&mut agent, 2, 1, WINDOW_OP_RESTORE, 0);
    assert_eq!(result(&mut agent), (2, OUTCOME_OK));
    assert!(!app_surface().maximized);

    manage(&mut agent, 3, 1, WINDOW_OP_MINIMIZE, 0);
    assert_eq!(result(&mut agent), (3, OUTCOME_OK));
    assert!(app_surface().minimized);

    manage(&mut agent, 4, 1, WINDOW_OP_RESTORE, 0);
    assert_eq!(result(&mut agent), (4, OUTCOME_OK));
    assert!(!app_surface().minimized);

    manage(&mut agent, 5, 1, WINDOW_OP_MOVE_TO_WORKSPACE, 3);
    assert_eq!(result(&mut agent), (5, OUTCOME_OK));
    assert_eq!(app_surface().workspace, 2);

    // Switch to workspace 3 (0-based 2).
    agent
        .send(
            CONSUMER,
            CONSUMER_REQ_SWITCH_WORKSPACE,
            Arguments::new().uint(6).uint(3),
        )
        .unwrap();
    assert_eq!(result(&mut agent), (6, OUTCOME_OK));
    assert_eq!(session.shared.input.locked().active_workspace, 2);

    // Denied window answers unknown.
    manage(&mut agent, 7, 2, WINDOW_OP_CLOSE, 0);
    assert_eq!(result(&mut agent), (7, OUTCOME_UNKNOWN));

    // Close delivers xdg_toplevel.close (opcode 1) to the app.
    manage(&mut agent, 8, 1, WINDOW_OP_CLOSE, 0);
    assert_eq!(result(&mut agent), (8, OUTCOME_OK));
    next(&mut app, XDG_TOPLEVEL, 1);

    // Without act=true, both requests answer denied.
    session.set_policy(agent_policy(&[], false));
    let mut ro_agent = session.consumer(ConsumerKind::Agent);
    manage(&mut ro_agent, 9, 1, WINDOW_OP_MINIMIZE, 0);
    assert_eq!(result(&mut ro_agent), (9, OUTCOME_DENIED));
    ro_agent
        .send(
            CONSUMER,
            CONSUMER_REQ_SWITCH_WORKSPACE,
            Arguments::new().uint(10).uint(1),
        )
        .unwrap();
    assert_eq!(result(&mut ro_agent), (10, OUTCOME_DENIED));

    // Screen reader cannot call manage_window.
    let mut reader = session.consumer(ConsumerKind::ScreenReader);
    manage(&mut reader, 1, 1, WINDOW_OP_CLOSE, 0);
    assert_eq!(error_code(&mut reader), CONSUMER_ERROR_NOT_AGENT);
}

/// Open popups (menus, popovers) are exposed as readable windows, inheriting
/// their client's app_id for deny_apps policy and their parent surface's
/// privacy mark.
#[test]
fn popups_are_exposed_and_inherit_client_policy_and_privacy() {
    let mut session = Session::new(agent_policy(&["org.example.Vault"], true));
    let mut app = session.app(APP, "org.example.Mail", "Mail");
    let _denied = session.app(APP + 1, "org.example.Vault", "Vault");

    // Open a popup on the allowed app (empty app_id/title, as xdg_popup has).
    const POPUP: u32 = 11;
    app.send(4, 0, Arguments::new().new_id(POPUP)).unwrap();
    roundtrip(&mut app, 91);
    session.map(APP, POPUP, SurfaceKind::Popup, "", "");

    // Open a popup on the denied app: must stay hidden even though its own app_id is "".
    session.map(APP + 1, POPUP, SurfaceKind::Popup, "", "");

    let mut agent = session.consumer(ConsumerKind::Agent);
    let first = next(&mut agent, CONSUMER, CONSUMER_EVT_WINDOW);
    let second = next(&mut agent, CONSUMER, CONSUMER_EVT_WINDOW);
    let ids = [uints(&first, 2)[0], uints(&second, 2)[0]];
    assert_eq!(ids, [1, 3]);
    // Window 4 (denied app's popup) is hidden.
    ask_snapshot(&mut agent, 1, 4);
    assert_eq!(result(&mut agent), (1, OUTCOME_UNKNOWN));

    // Reading window 3 (allowed app's popup) works through its provider.
    ask_snapshot(&mut agent, 2, 3);
    let request = next(&mut app, PROVIDER, PROVIDER_EVT_SNAPSHOT_REQUEST);
    let [req_serial, req_surface] = uints(&request, 2)[..] else {
        unreachable!()
    };
    assert_eq!(req_surface, POPUP);
    let bytes = codec::encode(&leaky_tree()).unwrap();
    let file = crystal_sys::shm::sealed_memfd("popup-tree", &bytes).unwrap();
    app.send_fd(
        PROVIDER,
        PROVIDER_REQ_SNAPSHOT,
        Arguments::new().uint(req_serial).uint(bytes.len() as u32),
        file.as_fd(),
    )
    .unwrap();
    let tree = received_tree(&mut agent, 2);
    assert!(!tree.nodes.is_empty());
}
