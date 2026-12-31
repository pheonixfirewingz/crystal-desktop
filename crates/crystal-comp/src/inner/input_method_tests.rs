//! In-process tests of composed text input over real inner-server
//! connections: an app with `zwp_text_input_v3` and `crystal-ime`'s
//! connection with `zwp_input_method_v2`.

use super::*;
use crate::sync::Locked;

const APP: u64 = 7;
const SURFACE: u32 = 10;
const TEXT_INPUT: u32 = 12;
const KEYBOARD: u32 = 13;
// The input method's objects.
const METHOD: u32 = 20;
const GRAB: u32 = 21;
const POPUP_SURFACE: u32 = 22;
const POPUP: u32 = 23;
const VIRTUAL_KEYBOARD: u32 = 24;

struct Session {
    shared: ClientShared,
}

impl Session {
    fn new() -> Self {
        Self {
            shared: ClientShared {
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
            },
        }
    }

    fn connect(&self, client_id: u64) -> Connection {
        let (server, client) = UnixStream::pair().unwrap();
        let shared = self.shared.clone();
        std::thread::spawn(move || serve_client(server, client_id, false, shared));
        let connection = Connection::from_stream(client).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        connection
    }

    /// A key from the seat, routed as `InnerServer::route_input` does once
    /// shortcuts are handled.
    fn key(&self, key: u32, pressed: bool) {
        {
            let mut hub = self.shared.input.locked();
            if !input_method::grab_key(&mut hub, key, pressed)
                && let Some((client, _)) = hub.keyboard_focus
            {
                queue_input(&mut hub, client, RoutedInput::Key { key, pressed });
            }
        }
        self.shared.bell.ring_clients();
    }

    fn focus(&self, focus: Option<(u64, u32)>) {
        set_keyboard_focus(&mut self.shared.input.locked(), focus);
        self.shared.bell.ring_clients();
    }
}

pub(super) fn globals(client: &mut Connection) -> HashMap<String, u32> {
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

pub(super) fn bind(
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
fn roundtrip(client: &mut Connection, id: u32) -> Vec<(u32, u16, Vec<u8>)> {
    client.send(1, 0, Arguments::new().new_id(id)).unwrap();
    let mut events = Vec::new();
    loop {
        let event = client.receive().unwrap();
        if (event.sender_id, event.opcode) == (id, 0) {
            return events;
        }
        events.push((event.sender_id, event.opcode, event.body));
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

/// An app with a surface, a keyboard, and a text input, focused.
fn app(session: &Session) -> Connection {
    let mut app = session.connect(APP);
    let globals = globals(&mut app);
    bind(&mut app, &globals, "wl_compositor", 4, 4);
    bind(&mut app, &globals, "wl_seat", 7, 5);
    bind(&mut app, &globals, "zwp_text_input_manager_v3", 1, 6);
    app.send(4, 0, Arguments::new().new_id(SURFACE)).unwrap();
    app.send(5, 1, Arguments::new().new_id(KEYBOARD)).unwrap();
    roundtrip(&mut app, 90);
    session
        .shared
        .surfaces
        .locked()
        .push(snapshot(APP, SURFACE, 100, 50));
    session.focus(Some((APP, SURFACE)));
    app.send(6, 1, Arguments::new().new_id(TEXT_INPUT).object(5))
        .unwrap();
    next(&mut app, TEXT_INPUT, 0);
    app
}

/// `crystal-ime`: an input method holding the keyboard.
fn method(session: &Session) -> Connection {
    let mut ime = session.connect(input_method::next_ime_client_id());
    let globals = globals(&mut ime);
    bind(&mut ime, &globals, "wl_seat", 7, 5);
    bind(&mut ime, &globals, "zwp_input_method_manager_v2", 1, 6);
    bind(&mut ime, &globals, "zwp_virtual_keyboard_manager_v1", 1, 7);
    bind(&mut ime, &globals, "wl_compositor", 4, 8);
    ime.send(6, 0, Arguments::new().object(5).new_id(METHOD))
        .unwrap();
    ime.send(METHOD, 5, Arguments::new().new_id(GRAB)).unwrap();
    roundtrip(&mut ime, 91);
    ime
}

pub(super) fn snapshot(client: u64, surface: u32, x: i32, y: i32) -> SurfaceSnapshot {
    SurfaceSnapshot {
        client_id: client,
        surface_id: surface,
        width: 400,
        height: 300,
        buffer_size: (400, 300),
        pixels: vec![0; 400 * 300].into(),
        title: String::new(),
        app_id: String::new(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: false,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x,
        y,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
        argb: false,
        glass_regions: Arc::from([]),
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

fn string_of(message: &Message) -> String {
    Reader::new(&message.body).string().unwrap().to_owned()
}

fn uints(message: &Message, count: usize) -> Vec<u32> {
    let mut reader = Reader::new(&message.body);
    (0..count).map(|_| reader.uint().unwrap()).collect()
}

/// Enables the text input with some state and commits.
fn enable(app: &mut Connection, purpose: u32) {
    app.send(TEXT_INPUT, 1, Arguments::new()).unwrap();
    app.send(
        TEXT_INPUT,
        3,
        Arguments::new().string("hello").int(5).int(5),
    )
    .unwrap();
    app.send(TEXT_INPUT, 5, Arguments::new().uint(0).uint(purpose))
        .unwrap();
    app.send(
        TEXT_INPUT,
        6,
        Arguments::new().int(30).int(40).int(2).int(16),
    )
    .unwrap();
    app.send(TEXT_INPUT, 7, Arguments::new()).unwrap();
}

#[test]
fn input_method_globals_are_only_on_the_ime_connection() {
    let session = Session::new();
    let mut public = session.connect(APP);
    let names = globals(&mut public);
    assert!(names.contains_key("zwp_text_input_manager_v3"));
    assert!(!names.contains_key("zwp_input_method_manager_v2"));
    assert!(!names.contains_key("zwp_virtual_keyboard_manager_v1"));
    let mut ime = session.connect(input_method::next_ime_client_id());
    let names = globals(&mut ime);
    assert!(names.contains_key("zwp_input_method_manager_v2"));
    assert!(names.contains_key("zwp_virtual_keyboard_manager_v1"));
}

#[test]
fn text_flows_between_the_field_and_the_input_method() {
    let session = Session::new();
    let mut ime = method(&session);
    let mut app = app(&session);
    enable(&mut app, 0);

    next(&mut ime, METHOD, 0); // activate
    let surrounding = next(&mut ime, METHOD, 2);
    assert_eq!(string_of(&surrounding), "hello");
    let content = next(&mut ime, METHOD, 4);
    assert_eq!(uints(&content, 2), [0, 0]);
    next(&mut ime, METHOD, 5); // done

    // Keys go to the grab, not to the app.
    session.key(30, true);
    let key = next(&mut ime, GRAB, 1);
    assert_eq!(uints(&key, 4)[2..], [30, 1]);
    session.key(30, false);
    next(&mut ime, GRAB, 1);
    assert!(
        roundtrip(&mut app, 92)
            .iter()
            .all(|&(sender, _, _)| sender != KEYBOARD)
    );

    // Preedit, then a commit with a deletion, reach the app at `done`.
    ime.send(METHOD, 1, Arguments::new().string("にほ").int(0).int(6))
        .unwrap();
    ime.send(METHOD, 3, Arguments::new().uint(1)).unwrap();
    let preedit = next(&mut app, TEXT_INPUT, 2);
    assert_eq!(string_of(&preedit), "にほ");
    let done = next(&mut app, TEXT_INPUT, 5);
    assert_eq!(uints(&done, 1), [1]);

    ime.send(METHOD, 0, Arguments::new().string("日本"))
        .unwrap();
    ime.send(METHOD, 2, Arguments::new().uint(1).uint(0))
        .unwrap();
    ime.send(METHOD, 3, Arguments::new().uint(2)).unwrap();
    let commit = next(&mut app, TEXT_INPUT, 3);
    assert_eq!(string_of(&commit), "日本");
    let delete = next(&mut app, TEXT_INPUT, 4);
    assert_eq!(uints(&delete, 2), [1, 0]);
    next(&mut app, TEXT_INPUT, 5);

    // Forwarded keys reach the app's keyboard.
    let keymap = crystal_sys::shm::memfd("test-keymap").unwrap();
    ime.send(7, 0, Arguments::new().object(5).new_id(VIRTUAL_KEYBOARD))
        .unwrap();
    ime.send_fd(
        VIRTUAL_KEYBOARD,
        0,
        Arguments::new().uint(1).uint(1),
        keymap.as_fd(),
    )
    .unwrap();
    ime.send(
        VIRTUAL_KEYBOARD,
        1,
        Arguments::new().uint(0).uint(31).uint(1),
    )
    .unwrap();
    let key = next(&mut app, KEYBOARD, 3);
    assert_eq!(uints(&key, 4)[2..], [31, 1]);

    // Disabling deactivates.
    app.send(TEXT_INPUT, 2, Arguments::new()).unwrap();
    app.send(TEXT_INPUT, 7, Arguments::new()).unwrap();
    next(&mut ime, METHOD, 1);
    next(&mut ime, METHOD, 5);
}

#[test]
fn password_fields_bypass_the_input_method() {
    let session = Session::new();
    let mut ime = method(&session);
    let mut app = app(&session);
    enable(&mut app, 8);
    next(&mut ime, METHOD, 0);
    let events = roundtrip(&mut ime, 93);
    // The content type arrives, the text does not.
    assert!(events.iter().any(|&(s, o, _)| (s, o) == (METHOD, 4)));
    assert!(events.iter().all(|&(s, o, _)| (s, o) != (METHOD, 2)));
    session.key(30, true);
    let key = next(&mut app, KEYBOARD, 3);
    assert_eq!(uints(&key, 4)[2..], [30, 1]);
}

#[test]
fn losing_focus_deactivates_and_a_second_method_is_unavailable() {
    let session = Session::new();
    let mut ime = method(&session);
    let mut app = app(&session);
    enable(&mut app, 0);
    next(&mut ime, METHOD, 0);
    next(&mut ime, METHOD, 5);
    session.focus(None);
    next(&mut ime, METHOD, 1);
    next(&mut ime, METHOD, 5);
    next(&mut app, TEXT_INPUT, 1); // leave

    let mut second = session.connect(input_method::next_ime_client_id());
    let names = globals(&mut second);
    bind(&mut second, &names, "wl_seat", 7, 5);
    bind(&mut second, &names, "zwp_input_method_manager_v2", 1, 6);
    second
        .send(6, 0, Arguments::new().object(5).new_id(METHOD))
        .unwrap();
    next(&mut second, METHOD, 6);
}

#[test]
fn popups_follow_the_cursor_and_hide_when_inactive() {
    let session = Session::new();
    let mut ime = method(&session);
    let mut app = app(&session);
    ime.send(8, 0, Arguments::new().new_id(POPUP_SURFACE))
        .unwrap();
    ime.send(
        METHOD,
        4,
        Arguments::new().new_id(POPUP).object(POPUP_SURFACE),
    )
    .unwrap();
    roundtrip(&mut ime, 94);
    let ime_client = session.shared.input.locked().ime.method_client().unwrap();
    {
        let mut popup = snapshot(ime_client, POPUP_SURFACE, 0, 0);
        popup.kind = SurfaceKind::Popup;
        popup.width = 200;
        popup.height = 60;
        session.shared.surfaces.locked().push(popup);
    }
    let popup = |session: &Session| {
        session
            .shared
            .surfaces
            .locked()
            .iter()
            .find(|s| (s.client_id, s.surface_id) == (ime_client, POPUP_SURFACE))
            .map(|s| (s.x, s.y, s.minimized))
            .unwrap()
    };
    enable(&mut app, 0);
    // Under the cursor at (100 + 30, 50 + 40), 16 high, with the gap.
    let rect = next(&mut ime, POPUP, 0);
    let values = uints(&rect, 4);
    assert_eq!(values, [0, (-20i32) as u32, 2, 16]);
    assert_eq!(popup(&session), (130, 110, false));
    app.send(TEXT_INPUT, 2, Arguments::new()).unwrap();
    app.send(TEXT_INPUT, 7, Arguments::new()).unwrap();
    next(&mut ime, METHOD, 1);
    assert!(popup(&session).2);
}

#[test]
fn a_free_picker_sits_mid_screen_takes_keys_and_copies_its_pick() {
    let session = Session::new();
    let mut ime = method(&session);
    let ime_client = session.shared.input.locked().ime.method_client().unwrap();
    // `Super+.` with no text field active.
    session.shared.input.locked().ime.request_picker();
    ime.send(8, 0, Arguments::new().new_id(POPUP_SURFACE))
        .unwrap();
    ime.send(
        METHOD,
        4,
        Arguments::new().new_id(POPUP).object(POPUP_SURFACE),
    )
    .unwrap();
    roundtrip(&mut ime, 95);
    {
        let mut popup = snapshot(ime_client, POPUP_SURFACE, 0, 0);
        popup.kind = SurfaceKind::Popup;
        popup.minimized = true;
        session.shared.surfaces.locked().push(popup);
    }
    {
        let mut surfaces = session.shared.surfaces.locked();
        let mut hub = session.shared.input.locked();
        input_method::place_popups(&mut hub.ime, &mut surfaces, (800, 600), false, true);
        let popup = surfaces.last().unwrap();
        assert_eq!((popup.x, popup.y, popup.minimized), (200, 100, false));
    }
    session.key(30, true);
    let key = next(&mut ime, GRAB, 1);
    assert_eq!(uints(&key, 4)[2..], [30, 1]);
    ime.send(METHOD, 0, Arguments::new().string("👍")).unwrap();
    ime.send(METHOD, 3, Arguments::new().uint(0)).unwrap();
    roundtrip(&mut ime, 96);
    let copied = session
        .shared
        .clipboard
        .locked()
        .selection
        .as_ref()
        .and_then(|selection| selection.compositor_text.clone());
    assert_eq!(copied.as_deref(), Some("👍"));
    // Closing the picker ends it: keys go back to apps.
    ime.send(POPUP, 0, Arguments::new()).unwrap();
    roundtrip(&mut ime, 97);
    let mut hub = session.shared.input.locked();
    assert!(!input_method::grab_key(&mut hub, 31, true));
}

#[test]
fn text_input_v2_takes_actions_and_panel_hints_and_refuses_bad_actions() {
    let session = Session::new();
    let mut app = session.connect(APP);
    let globals = globals(&mut app);
    bind(&mut app, &globals, "wl_seat", 7, 5);
    bind(&mut app, &globals, "zwp_text_input_manager_v3", 2, 6);
    app.send(6, 1, Arguments::new().new_id(TEXT_INPUT).object(5))
        .unwrap();
    let submit = 1u32.to_ne_bytes();
    app.send(TEXT_INPUT, 8, Arguments::new().array(&submit))
        .unwrap();
    app.send(TEXT_INPUT, 9, Arguments::new()).unwrap();
    app.send(TEXT_INPUT, 10, Arguments::new()).unwrap();
    app.send(TEXT_INPUT, 7, Arguments::new()).unwrap();
    roundtrip(&mut app, 90);
    // `none` may not be listed.
    let none = 0u32.to_ne_bytes();
    app.send(TEXT_INPUT, 8, Arguments::new().array(&none))
        .unwrap();
    app.send(1, 0, Arguments::new().new_id(91)).unwrap();
    // The connection ends in an error, before the sync is answered.
    let error = loop {
        match app.receive() {
            Ok(event) if (event.sender_id, event.opcode) == (1, 0) => break true,
            Ok(event) if event.sender_id == 91 => break false,
            Ok(_) => continue,
            Err(_) => break true,
        }
    };
    assert!(error);
}

#[test]
fn osk_popup_docks_at_bottom_and_panel_hints_toggle_osk_request() {
    let session = Session::new();
    let mut app = session.connect(APP);
    let globals = globals(&mut app);
    bind(&mut app, &globals, "wl_compositor", 4, 4);
    bind(&mut app, &globals, "wl_seat", 7, 5);
    bind(&mut app, &globals, "zwp_text_input_manager_v3", 2, 6);
    app.send(4, 0, Arguments::new().new_id(SURFACE)).unwrap();
    app.send(5, 1, Arguments::new().new_id(KEYBOARD)).unwrap();
    roundtrip(&mut app, 89);
    session
        .shared
        .surfaces
        .locked()
        .push(snapshot(APP, SURFACE, 100, 50));
    session.focus(Some((APP, SURFACE)));
    app.send(6, 1, Arguments::new().new_id(TEXT_INPUT).object(5))
        .unwrap();
    next(&mut app, TEXT_INPUT, 0);
    let mut ime = method(&session);
    let ime_client = session.shared.input.locked().ime.method_client().unwrap();

    // Activate the app's text input near the bottom of the screen.
    app.send(TEXT_INPUT, 1, Arguments::new()).unwrap();
    app.send(
        TEXT_INPUT,
        6,
        Arguments::new().int(100).int(450).int(2).int(20),
    )
    .unwrap();
    app.send(TEXT_INPUT, 7, Arguments::new()).unwrap();
    roundtrip(&mut app, 90);
    next(&mut ime, METHOD, 5);

    // `show_input_panel` (9) and `hide_input_panel` (10) record OSK requests.
    app.send(TEXT_INPUT, 9, Arguments::new()).unwrap();
    roundtrip(&mut app, 91);
    assert_eq!(
        session.shared.input.locked().ime.osk_requested.take(),
        Some(true)
    );
    app.send(TEXT_INPUT, 10, Arguments::new()).unwrap();
    roundtrip(&mut app, 92);
    assert_eq!(
        session.shared.input.locked().ime.osk_requested.take(),
        Some(false)
    );

    // Open both a candidate strip popup and an OSK popup.
    const CAND_SURFACE: u32 = 12;
    const CAND_POPUP: u32 = 13;
    const OSK_SURFACE: u32 = 14;
    const OSK_POPUP: u32 = 15;
    for (surf, pop) in [(CAND_SURFACE, CAND_POPUP), (OSK_SURFACE, OSK_POPUP)] {
        ime.send(8, 0, Arguments::new().new_id(surf)).unwrap();
        ime.send(METHOD, 4, Arguments::new().new_id(pop).object(surf))
            .unwrap();
    }
    roundtrip(&mut ime, 93);
    {
        let mut surfaces = session.shared.surfaces.locked();
        let mut cand = snapshot(ime_client, CAND_SURFACE, 0, 0);
        cand.kind = SurfaceKind::Popup;
        cand.width = 240;
        cand.height = 52;
        surfaces.push(cand);
        let mut osk = snapshot(ime_client, OSK_SURFACE, 0, 0);
        osk.kind = SurfaceKind::Popup;
        osk.width = 720;
        osk.height = 236;
        surfaces.push(osk);
    }

    // Tablet/desktop layout: OSK docks centered with 8px margin; candidates stay above it.
    {
        let mut surfaces = session.shared.surfaces.locked();
        let mut hub = session.shared.input.locked();
        input_method::place_popups(&mut hub.ime, &mut surfaces, (1000, 800), false, true);
        let cand = surfaces
            .iter()
            .find(|s| s.surface_id == CAND_SURFACE)
            .unwrap();
        let osk = surfaces
            .iter()
            .find(|s| s.surface_id == OSK_SURFACE)
            .unwrap();
        assert!(!osk.minimized);
        assert_eq!((osk.x, osk.y), (140, 800 - 236 - 8));
        assert!(cand.y + cand.height as i32 <= osk.y);

        // Phone layout: OSK clears the 24px home bar.
        surfaces
            .iter_mut()
            .find(|s| s.surface_id == OSK_SURFACE)
            .unwrap()
            .width = 390;
        input_method::place_popups(&mut hub.ime, &mut surfaces, (390, 844), true, false);
        let osk = surfaces
            .iter()
            .find(|s| s.surface_id == OSK_SURFACE)
            .unwrap();
        assert_eq!(
            (osk.x, osk.y),
            (
                0,
                844 - 236 - crystal_renderer::Theme::PHONE_HOME_BAR_HEIGHT as i32
            )
        );
    }
}
