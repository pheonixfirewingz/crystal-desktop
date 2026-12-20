//! Clients that stall, leave, or lose their input to the lock screen, over
//! real inner-server connections.

use super::input_method_tests::{bind, globals};
use super::tests::{shell_surface, test_server};
use super::*;
use crystal_sys::pipe::nonblocking_read_pipe;
use std::io::Read;

const APP: u64 = 7;
const SEAT: u32 = 10;
const DATA_MANAGER: u32 = 11;
const DATA_DEVICE: u32 = 12;
const PRIMARY_MANAGER: u32 = 13;
const PRIMARY_DEVICE: u32 = 14;
const COMPOSITOR: u32 = 15;
const SURFACE: u32 = 16;
const POINTER: u32 = 17;

type Served = JoinHandle<io::Result<()>>;

fn connect(server: &InnerServer, client_id: u64) -> (Connection, Served) {
    let shared = ClientShared {
        bell: Arc::clone(&server.bell),
        surfaces: Arc::clone(&server.surfaces),
        presentation: Arc::clone(&server.presentation),
        presented_at: Arc::clone(&server.presented_at),
        keymap: Arc::clone(&server.keymap),
        output_size: Arc::clone(&server.output_size),
        physical_output_size: Arc::clone(&server.physical_output_size),
        output_scale_120: Arc::clone(&server.output_scale_120),
        input: Arc::clone(&server.input),
        clipboard: Arc::clone(&server.clipboard),
        theme: Arc::clone(&server.theme),
        gpu: server.gpu.clone(),
        a11y: Arc::clone(&server.a11y),
    };
    let (stream, client) = UnixStream::pair().unwrap();
    let trusted = client_id == SHELL_CLIENT;
    let thread = std::thread::spawn(move || serve_client(stream, client_id, trusted, shared));
    let connection = Connection::from_stream(client).unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    (connection, thread)
}

/// Waits until the server handled everything `client` sent, and returns the
/// events that arrived meanwhile.
fn sync(client: &mut Connection, callback: u32) -> Vec<Message> {
    let mut events = Vec::new();
    // The server sends what others queued after each request it handles, so
    // the second reply follows everything queued before this call.
    for _ in 0..2 {
        client
            .send(1, 0, Arguments::new().new_id(callback))
            .unwrap();
        loop {
            let event = client.receive().unwrap();
            if event.sender_id == callback {
                break;
            }
            events.push(event);
        }
    }
    events
}

/// Connects an app with a surface, a pointer, and both clipboard devices.
fn app(server: &InnerServer, client_id: u64) -> (Connection, Served) {
    let (mut client, thread) = connect(server, client_id);
    let names = globals(&mut client);
    bind(&mut client, &names, "wl_seat", 7, SEAT);
    bind(&mut client, &names, "wl_compositor", 4, COMPOSITOR);
    bind(
        &mut client,
        &names,
        "wl_data_device_manager",
        3,
        DATA_MANAGER,
    );
    bind(
        &mut client,
        &names,
        "zwp_primary_selection_device_manager_v1",
        1,
        PRIMARY_MANAGER,
    );
    let device = |id: u32| Arguments::new().new_id(id).object(SEAT);
    client.send(DATA_MANAGER, 1, device(DATA_DEVICE)).unwrap();
    client
        .send(PRIMARY_MANAGER, 1, device(PRIMARY_DEVICE))
        .unwrap();
    client
        .send(COMPOSITOR, 0, Arguments::new().new_id(SURFACE))
        .unwrap();
    client
        .send(SEAT, 0, Arguments::new().new_id(POINTER))
        .unwrap();
    sync(&mut client, 40);
    (client, thread)
}

/// Queues a clipboard event for `client`, as a peer's thread does.
fn push_clipboard(server: &InnerServer, client: u64, event: ClipboardEvent) {
    server.clipboard.locked().push(client, event);
    server.bell.ring(client);
}

/// The new offer among `events`, introduced by object `device`.
fn offer_in(events: &[Message], device: u32) -> u32 {
    events
        .iter()
        .find(|event| (event.sender_id, event.opcode) == (device, 0))
        .map(|event| Reader::new(&event.body).uint().unwrap())
        .expect("an offer")
}

fn text_selection(client: u64, source: u32) -> SelectionDescriptor {
    SelectionDescriptor {
        client,
        source,
        mime_types: vec!["text/plain".into()],
        actions: 1,
        compositor_text: None,
        compositor_bytes: None,
    }
}

/// Reads `pipe` to its end, for at most 10 s.
fn read_to_end(pipe: &File) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 1 << 16];
    loop {
        match (&*pipe).read(&mut chunk) {
            Ok(0) => return bytes,
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [PollFd::readable(pipe.as_fd())];
                let ready = crystal_sys::poll::wait(&mut fds, Some(Duration::from_secs(10)));
                assert_ne!(ready.unwrap(), 0, "the pipe never ended");
            }
            Err(error) => panic!("{error}"),
        }
    }
}

/// An app that does not read for a while loses neither its connection nor a
/// click. Of the pointer motion it gets the last position before each click.
#[test]
fn a_client_that_stops_reading_keeps_its_connection_and_its_clicks() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    {
        let mut hub = server.input.locked();
        // Far more than the socket and the output queue hold.
        for step in 0..200_000u32 {
            let x = f64::from(step % 4000);
            let motion = RoutedInput::PointerMotion { x, y: 3.0 };
            queue_input(&mut hub, APP, motion);
            if step == 100_000 || step == 150_000 {
                let pressed = step == 100_000;
                let button = 0x110;
                queue_input(
                    &mut hub,
                    APP,
                    RoutedInput::PointerButton { button, pressed },
                );
            }
        }
        let motion = RoutedInput::PointerMotion { x: 5000.0, y: 6.0 };
        queue_input(&mut hub, APP, motion);
    }
    server.bell.ring(APP);
    wait_until(|| !server.input.locked().queues.contains_key(&APP));
    // Not reading yet: the thread must survive this on its own.
    std::thread::sleep(Duration::from_millis(50));
    let last = (to_fixed(5000.0), to_fixed(6.0));
    let mut position = (0, 0);
    let mut clicks = Vec::new();
    // Reading is enough to get the rest: the client asks for nothing.
    while position != last {
        let event = client.receive().unwrap();
        let mut reader = Reader::new(&event.body);
        match (event.sender_id, event.opcode) {
            (POINTER, 2) => {
                reader.uint().unwrap();
                position = (reader.int().unwrap(), reader.int().unwrap());
            }
            (POINTER, 3) => {
                for _ in 0..3 {
                    reader.uint().unwrap();
                }
                clicks.push((position.0, reader.uint().unwrap()));
            }
            _ => {}
        }
    }
    // Each click comes right after the position it happened at.
    let at = |step: u32| to_fixed(f64::from(step % 4000));
    assert_eq!(clicks, [(at(100_000), 1), (at(150_000), 0)]);
    sync(&mut client, 41);
    drop(client);
    let _ = thread.join().unwrap();
}

fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("nothing happened in 10 s");
}

/// Answers to a drag offer may still be on their way when the drag leaves.
#[test]
fn late_answers_to_an_offer_the_drag_left_are_ignored() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    let drag = |source| DragDescriptor {
        source: Some(text_selection(9, source)),
        origin_client: 9,
        origin_surface: 1,
        icon_surface: None,
        target: Some((APP, SURFACE)),
        dropped: false,
        copy: false,
        toplevel: None,
    };
    let enter = |client: &mut Connection, source, callback| {
        server.clipboard.locked().drag = Some(drag(source));
        let event = ClipboardEvent::DragEnter {
            source: Some(text_selection(9, source)),
            surface: SURFACE,
            x: 1.0,
            y: 1.0,
        };
        push_clipboard(&server, APP, event);
        offer_in(&sync(client, callback), DATA_DEVICE)
    };
    let accept = || Arguments::new().uint(1).optional_string(Some("text/plain"));
    let left = enter(&mut client, 3, 41);
    push_clipboard(&server, APP, ClipboardEvent::DragLeave);
    sync(&mut client, 42);
    // The drag goes on over another window.
    client.send(left, 0, accept()).unwrap();
    client
        .send(left, 4, Arguments::new().uint(1).uint(1))
        .unwrap();
    let (reader, writer) = nonblocking_read_pipe().unwrap();
    let mime_type = Arguments::new().string("text/plain");
    client.send_fd(left, 1, mime_type, writer.as_fd()).unwrap();
    drop(writer);
    client.send(left, 3, Arguments::new()).unwrap();
    client.send(left, 2, Arguments::new()).unwrap();
    sync(&mut client, 43);
    assert_eq!(read_to_end(&reader), b"");
    assert!(
        server.clipboard.locked().drag.is_some(),
        "destroying a left offer ended the drag"
    );

    // Answers after the client's own `finish` are still its mistake.
    let taken = enter(&mut client, 4, 44);
    client.send(taken, 0, accept()).unwrap();
    client
        .send(taken, 4, Arguments::new().uint(1).uint(1))
        .unwrap();
    sync(&mut client, 45);
    push_clipboard(&server, APP, ClipboardEvent::DragDrop);
    sync(&mut client, 46);
    client.send(taken, 3, Arguments::new()).unwrap();
    client.send(taken, 0, accept()).unwrap();
    let error = thread.join().unwrap().unwrap_err();
    assert!(error.to_string().contains("already finished"), "{error}");
}

/// Pasting from an app that is gone gives an empty paste at once, and the
/// app's queue does not come back.
#[test]
fn a_paste_from_a_departed_client_ends_at_once() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    let gone = 41;
    let selection = Some(text_selection(gone, 3));
    push_clipboard(&server, APP, ClipboardEvent::Selection(selection.clone()));
    let offer = offer_in(&sync(&mut client, 41), DATA_DEVICE);
    push_clipboard(&server, APP, ClipboardEvent::PrimarySelection(selection));
    let primary = offer_in(&sync(&mut client, 42), PRIMARY_DEVICE);
    for (offer, receive) in [(offer, 1), (primary, 0)] {
        let (reader, writer) = nonblocking_read_pipe().unwrap();
        let mime_type = Arguments::new().string("text/plain");
        client
            .send_fd(offer, receive, mime_type, writer.as_fd())
            .unwrap();
        drop(writer);
        assert_eq!(read_to_end(&reader), b"");
    }
    assert!(!server.clipboard.locked().queues.contains_key(&gone));
    drop(client);
    let _ = thread.join().unwrap();
    assert!(!server.clipboard.locked().queues.contains_key(&APP));
}

/// Apps that ask for compositor-held data and never read it hold a bounded
/// number of pastes, and other apps' pastes go through.
#[test]
fn unread_pastes_are_bounded_and_do_not_block_others() {
    let server = test_server(Vec::new());
    let text: Arc<str> = "x".repeat(1 << 20).into();
    let paste_offer = |id: u64| {
        let (mut client, thread) = app(&server, id);
        let selection = SelectionDescriptor {
            compositor_text: Some(Arc::clone(&text)),
            ..text_selection(0, 0)
        };
        push_clipboard(&server, id, ClipboardEvent::Selection(Some(selection)));
        let offer = offer_in(&sync(&mut client, 41), DATA_DEVICE);
        (client, thread, offer)
    };
    let paste = |client: &mut Connection, offer: u32| {
        let (reader, writer) = nonblocking_read_pipe().unwrap();
        let mime_type = Arguments::new().string("text/plain");
        client.send_fd(offer, 1, mime_type, writer.as_fd()).unwrap();
        reader
    };
    let (mut hostile, hostile_thread, offer) = paste_offer(APP);
    let unread: Vec<File> = (0..20).map(|_| paste(&mut hostile, offer)).collect();
    sync(&mut hostile, 42);

    let (mut other, other_thread, offer) = paste_offer(8);
    let reader = paste(&mut other, offer);
    assert_eq!(read_to_end(&reader).len(), text.len());

    // The hostile client's newest pastes still work; the older ones ended.
    let complete = unread
        .iter()
        .filter(|reader| read_to_end(reader).len() == text.len())
        .count();
    assert!((1..=4).contains(&complete), "{complete} pastes were kept");
    for (client, thread) in [(hostile, hostile_thread), (other, other_thread)] {
        drop(client);
        let _ = thread.join().unwrap();
    }
    // Nothing is left, so no thread is.
    wait_until(|| Arc::strong_count(&text) == 1);
}

/// Input keeps coming after a client that had the pointer, a button, and a
/// drag is gone. None of it may be queued for the client.
#[test]
fn a_departed_client_leaves_no_input_queue_behind() {
    let server = test_server(Vec::new());
    let (client, thread) = app(&server, APP);
    let id = (APP, SURFACE);
    {
        let mut hub = server.input.locked();
        hub.pointer_focus = Some(id);
        hub.keyboard_grab = Some(id);
        hub.view_focus = Some(id);
        hub.swap_dragging = Some(id);
        hub.window_tags.insert(id, "tag".into());
        hub.rule_opacity.insert(id, 1);
    }
    drop(client);
    let _ = thread.join().unwrap();
    for pressed in [true, false] {
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed,
        });
        server.forward_input(InputEvent::PointerDelta {
            dx: 1.0,
            dy: 1.0,
            unaccel_dx: 1.0,
            unaccel_dy: 1.0,
        });
        server.forward_input(InputEvent::PointerMotion { x: 9.0, y: 9.0 });
        server.forward_input(InputEvent::Key { key: 30, pressed });
    }
    let hub = server.input.locked();
    assert!(!hub.queues.contains_key(&APP));
    assert!(hub.window_tags.is_empty() && hub.rule_opacity.is_empty());
}

/// A shell that ends with a panel open gives the keyboard back.
#[test]
fn a_shell_that_ends_with_a_panel_open_returns_the_keyboard() {
    let server = test_server(Vec::new());
    let (mut shell, thread) = connect(&server, SHELL_CLIENT);
    sync(&mut shell, 2);
    {
        let mut hub = server.input.locked();
        hub.keyboard_focus = Some((APP, 1));
        hub.shell_ready = true;
        hub.active_panel = Some(protocol::PANEL_START);
        hub.portal_inhibited = true;
        hub.portal_shortcuts.push((1, 0, 30));
        hub.reserved_bottom = 48;
        set_keyboard_grab(&mut hub, Some((SHELL_CLIENT, 3)));
        hub.queues.clear();
    }
    drop(shell);
    let _ = thread.join().unwrap();
    server.forward_input(InputEvent::Key {
        key: 30,
        pressed: true,
    });
    let hub = server.input.locked();
    assert_eq!((hub.active_panel, hub.keyboard_grab), (None, None));
    assert!(!hub.shell_ready && !hub.portal_inhibited);
    assert!(hub.portal_shortcuts.is_empty());
    assert_eq!(hub.reserved_bottom, 48);
    assert!(!hub.queues.contains_key(&SHELL_CLIENT));
    let events: Vec<_> = hub.queues[&APP].iter().collect();
    assert!(
        matches!(
            events[..],
            [
                RoutedInput::KeyboardEnter { surface: 1 },
                RoutedInput::Modifiers { .. },
                RoutedInput::Key { key: 30, .. },
            ]
        ),
        "{events:?}"
    );
}

fn key(server: &InnerServer, key: u32, pressed: bool) {
    server.forward_input(InputEvent::Key { key, pressed });
}

/// A server with a panel under the pointer and the app focused.
fn lockable_server() -> InnerServer {
    let area = Rect {
        x: 100,
        y: 100,
        width: 50,
        height: 50,
    };
    let panel = shell_surface(3, SurfaceKind::Panel, area, vec![0xff00_0000; 2500]);
    let server = test_server(vec![panel]);
    server.input.locked().keyboard_focus = Some((APP, 1));
    server.forward_input(InputEvent::PointerMotion { x: 120.0, y: 120.0 });
    server
}

/// Super+L: the releases of Super and L go to the lock screen. After
/// unlocking, T is a letter and not Super+T.
#[test]
fn locking_releases_what_is_held_and_unlocking_syncs_the_modifiers() {
    let server = lockable_server();
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    key(&server, 125, true);
    key(&server, 38, true);
    assert!(server.take_lock_request());
    server.input.locked().queues.clear();
    server.set_session_locked(true);
    {
        let mut hub = server.input.locked();
        let shell = Vec::from(hub.queues.remove(&SHELL_CLIENT).unwrap());
        assert!(
            matches!(
                shell[..],
                [
                    RoutedInput::PointerButton {
                        button: 0x110,
                        pressed: false
                    },
                    RoutedInput::PointerLeave { surface: 3 },
                ]
            ),
            "{shell:?}"
        );
        let app = hub.queues.remove(&APP).unwrap();
        assert!(
            matches!(app.front(), Some(RoutedInput::KeyboardLeave { surface: 1 }))
                && app.len() == 1,
            "{app:?}"
        );
        // A window that opens now waits for the keyboard.
        set_keyboard_focus(&mut hub, Some((8, 5)));
        assert!(hub.queues.is_empty());
    }
    for code in [38, 125] {
        server.track_locked_input(InputEvent::Key {
            key: code,
            pressed: false,
        });
    }
    server.track_locked_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    // Caps Lock was switched on.
    server.track_locked_input(InputEvent::Modifiers {
        depressed: 0,
        latched: 0,
        locked: 2,
        group: 0,
    });
    assert!(server.input.locked().queues.is_empty());
    server.set_session_locked(false);
    key(&server, 20, true);
    assert!(!server.take_terminal_request(), "Super was still held");
    let hub = server.input.locked();
    let events: Vec<_> = hub.queues[&8].iter().collect();
    assert!(
        matches!(
            events[..],
            [
                RoutedInput::KeyboardEnter { surface: 5 },
                RoutedInput::Modifiers {
                    depressed: 0,
                    locked: 2,
                    ..
                },
                RoutedInput::Key {
                    key: 20,
                    pressed: true
                },
            ]
        ),
        "{events:?}"
    );
    assert!(matches!(
        hub.queues[&SHELL_CLIENT].front(),
        Some(RoutedInput::PointerEnter { surface: 3, .. })
    ));
}

/// Keys held across the unlock: modifiers count, but no window sees the
/// release of a key it never saw pressed, and releasing Super opens nothing.
#[test]
fn keys_held_across_the_unlock_keep_their_release_to_themselves() {
    const ENTER: u32 = 28;
    let server = lockable_server();
    server.set_session_locked(true);
    for code in [125, ENTER] {
        server.track_locked_input(InputEvent::Key {
            key: code,
            pressed: true,
        });
    }
    server.set_session_locked(false);
    server.input.locked().queues.clear();
    assert!(server.input.locked().super_down);
    key(&server, ENTER, true); // A repeat.
    key(&server, ENTER, false);
    key(&server, 125, false);
    {
        let hub = server.input.locked();
        assert!(hub.queues.is_empty());
        assert!(!hub.super_down);
        assert_eq!(hub.active_panel, None);
    }
    key(&server, ENTER, true);
    assert_eq!(server.input.locked().queues[&APP].len(), 1);
}
