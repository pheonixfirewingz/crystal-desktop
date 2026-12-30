//! Clients that stall, leave, or lose their input to the lock screen, over
//! real inner-server connections.

use super::input_method_tests::{bind, globals};
use super::tests::{shell_surface, test_server};
use super::*;
use crystal_sys::pipe::nonblocking_read_pipe;
use std::io::{Read, Write};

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
        keymap: Arc::clone(&server.keymap),
        output_size: Arc::clone(&server.output_size),
        physical_output_size: Arc::clone(&server.physical_output_size),
        output_scale_120: Arc::clone(&server.output_scale_120),
        input: Arc::clone(&server.input),
        clipboard: Arc::clone(&server.clipboard),
        theme: Arc::clone(&server.theme),
        gpu: server.gpu.clone(),
        a11y: Arc::clone(&server.a11y),
        sandbox: Arc::clone(&server.sandbox),
        pending_clients: Arc::clone(&server.pending_clients),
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
        icon_offset: (0, 0),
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
/// unlocking, T is a letter and not Super+T, and keys held across unlock
/// keep their releases to themselves.
#[test]
fn locking_releases_held_input_and_unlocking_syncs_modifiers() {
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
    drop(hub);

    // Keys held across unlock: modifiers count, but no window sees the
    // release of a key it never saw pressed, and releasing Super opens nothing.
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

/// Queues `events` for `APP` and returns what its pointer received.
fn pointer_events(
    server: &InnerServer,
    client: &mut Connection,
    events: &[RoutedInput],
) -> Vec<Message> {
    {
        let mut hub = server.input.locked();
        for event in events {
            queue_input(&mut hub, APP, *event);
        }
    }
    server.bell.ring(APP);
    sync(client, 42)
        .into_iter()
        .filter(|event| event.sender_id == POINTER)
        .collect()
}

#[test]
fn input_events_and_high_res_timestamps_carry_the_time_they_happened() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    let before = crystal_sys::time::monotonic().as_millis() as u32;
    let events = pointer_events(
        &server,
        &mut client,
        &[
            RoutedInput::PointerMotion { x: 3.0, y: 4.0 },
            RoutedInput::PointerButton {
                button: 0x110,
                pressed: true,
            },
        ],
    );
    let after = crystal_sys::time::monotonic().as_millis() as u32;
    let times: Vec<u32> = events
        .iter()
        .filter_map(|event| {
            let mut reader = Reader::new(&event.body);
            match event.opcode {
                2 => Some(reader.uint().unwrap()),
                3 => {
                    reader.uint().unwrap();
                    Some(reader.uint().unwrap())
                }
                _ => None,
            }
        })
        .collect();
    assert_eq!(times.len(), 2);
    for time in times {
        assert!(
            (before..=after).contains(&time),
            "{before} <= {time} <= {after}"
        );
    }

    // High-resolution input timestamps come just before the events they stamp.
    map_app_surface(&mut client);
    bind_through(
        &mut client,
        66,
        &[("zwp_input_timestamps_manager_v1", 1, 68)],
    );
    client
        .send(68, 2, Arguments::new().new_id(69).object(POINTER))
        .unwrap();
    sync(&mut client, 90);
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    server.forward_input(InputEvent::PointerMotion { x, y });
    server.forward_input(InputEvent::PointerMotion { x: x + 1.0, y });
    let events = sync(&mut client, 91);
    let motion = events
        .iter()
        .position(|e| (e.sender_id, e.opcode) == (POINTER, 2))
        .unwrap();
    let stamp = &events[motion - 1];
    assert_eq!((stamp.sender_id, stamp.opcode), (69, 0));
    let mut reader = Reader::new(&stamp.body);
    let seconds = (u64::from(reader.uint().unwrap()) << 32) | u64::from(reader.uint().unwrap());
    let nanos = u64::from(reader.uint().unwrap());
    let msec = Reader::new(&events[motion].body).uint().unwrap();
    assert_eq!(
        ((seconds * 1000 + nanos / 1_000_000) & 0xffff_ffff) as u32,
        msec
    );
    // One stamp per event with a time: the enter and frames have none.
    let timed = events
        .iter()
        .filter(|e| e.sender_id == POINTER && e.opcode == 2)
        .count();
    assert_eq!(events.iter().filter(|e| e.sender_id == 69).count(), timed);
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn touchpad_scrolling_is_finger_scrolling_that_stops() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    let events = pointer_events(
        &server,
        &mut client,
        &[
            RoutedInput::PointerAxis {
                axis: 0,
                value: 6.0,
                source: ScrollSource::Finger,
                v120: 0,
                inverted: true,
            },
            RoutedInput::PointerAxisStop { axis: 0 },
            RoutedInput::PointerAxis {
                axis: 0,
                value: 15.0,
                source: ScrollSource::Wheel,
                v120: 120,
                inverted: false,
            },
        ],
    );
    let opcodes: Vec<(u16, u32)> = events
        .iter()
        .map(|event| {
            let first = Reader::new(&event.body).uint().unwrap_or(u32::MAX);
            (event.opcode, first)
        })
        .collect();
    // v7 pointer: source, axis, frame; stop, frame; source, discrete,
    // axis, frame.
    assert_eq!(
        opcodes
            .iter()
            .map(|(opcode, _)| *opcode)
            .collect::<Vec<_>>(),
        [6, 4, 5, 7, 5, 6, 8, 4, 5]
    );
    assert_eq!(opcodes[0].1, 1, "finger source");
    assert_eq!(opcodes[5].1, 0, "wheel source");
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn a_cursor_surface_shows_its_own_image_at_its_hotspot() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    // `app` bound its registry as object 2.
    client.send(1, 1, Arguments::new().new_id(60)).unwrap();
    let shm = sync(&mut client, 61)
        .into_iter()
        .find_map(|event| {
            let mut reader = Reader::new(&event.body);
            let name = reader.uint().ok()?;
            (event.sender_id == 60 && reader.string().ok()? == "wl_shm").then_some(name)
        })
        .unwrap();
    let args = Arguments::new()
        .uint(shm)
        .string("wl_shm")
        .uint(1)
        .new_id(50);
    client.send(60, 0, args).unwrap();
    let mut file = super::tests::memfd().unwrap();
    let pixels: Vec<u8> = (0..16u32)
        .flat_map(|i| (0xff00_0000 | i).to_ne_bytes())
        .collect();
    file.write_all(&pixels).unwrap();
    client
        .send_fd(50, 0, Arguments::new().new_id(51).int(64), file.as_fd())
        .unwrap();
    let args = Arguments::new()
        .new_id(52)
        .int(0)
        .int(4)
        .int(4)
        .int(16)
        .uint(0);
    client.send(51, 0, args).unwrap();
    client
        .send(COMPOSITOR, 0, Arguments::new().new_id(53))
        .unwrap();
    server.input.locked().pointer_focus = Some((APP, SURFACE));
    let set_cursor = Arguments::new().uint(0).object(53).int(1).int(2);
    client.send(POINTER, 0, set_cursor).unwrap();
    // Nothing committed yet: the arrow stays.
    sync(&mut client, 43);
    assert_eq!(server.client_cursor(), None);
    client
        .send(53, 1, Arguments::new().object(52).int(0).int(0))
        .unwrap();
    client.send(53, 6, Arguments::new()).unwrap();
    let events = sync(&mut client, 44);
    assert!(events.iter().any(|e| e.sender_id == 52 && e.opcode == 0));
    let cursor = server.client_cursor().expect("the client's image");
    assert_eq!(
        (cursor.width, cursor.height, cursor.hotspot),
        (4, 4, (1, 2))
    );
    assert_eq!(cursor.pixels[5], 0xff00_0005);
    // Attaching with an offset moves the image, so the hotspot follows.
    client
        .send(53, 1, Arguments::new().object(52).int(1).int(1))
        .unwrap();
    client.send(53, 6, Arguments::new()).unwrap();
    sync(&mut client, 45);
    assert_eq!(server.client_cursor().unwrap().hotspot, (0, 1));
    // Another client under the pointer does not show it.
    server.input.locked().pointer_focus = Some((APP + 1, 1));
    assert_eq!(server.client_cursor(), None);
    drop(client);
    let _ = thread.join().unwrap();
}

/// Binds the globals `names` through a second registry (object 60).
fn bind_more(client: &mut Connection, names: &[(&str, u32, u32)]) {
    bind_through(client, 60, names);
}

/// Binds the globals `names` through a new registry `registry` (the
/// sync after it is `registry + 1`).
fn bind_through(client: &mut Connection, registry: u32, names: &[(&str, u32, u32)]) {
    client
        .send(1, 1, Arguments::new().new_id(registry))
        .unwrap();
    let globals: Vec<(u32, String)> = sync(client, registry + 1)
        .into_iter()
        .filter(|event| event.sender_id == registry)
        .filter_map(|event| {
            let mut reader = Reader::new(&event.body);
            Some((reader.uint().ok()?, reader.string().ok()?.to_owned()))
        })
        .collect();
    for &(interface, version, id) in names {
        let name = globals.iter().find(|(_, i)| i == interface).unwrap().0;
        let args = Arguments::new()
            .uint(name)
            .string(interface)
            .uint(version)
            .new_id(id);
        client.send(registry, 0, args).unwrap();
    }
}

#[test]
fn a_synchronized_subsurface_shows_its_commits_with_its_parents() {
    const SHM: u32 = 50;
    const SUBCOMPOSITOR: u32 = 62;
    const CHILD: u32 = 70;
    const SUBSURFACE: u32 = 71;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(
        &mut client,
        &[("wl_shm", 1, SHM), ("wl_subcompositor", 1, SUBCOMPOSITOR)],
    );
    let mut file = super::tests::memfd().unwrap();
    file.write_all(&[0xff; 64]).unwrap();
    client
        .send_fd(SHM, 0, Arguments::new().new_id(51).int(64), file.as_fd())
        .unwrap();
    // Buffers 52..=55: 2x2, 1x1, 2x1, 1x2.
    for (id, (width, height)) in [(52, (2, 2)), (53, (1, 1)), (54, (2, 1)), (55, (1, 2))] {
        let args = Arguments::new()
            .new_id(id)
            .int(0)
            .int(width)
            .int(height)
            .int(8)
            .uint(0);
        client.send(51, 0, args).unwrap();
    }
    let attach = |client: &mut Connection, surface: u32, buffer: u32| {
        client
            .send(surface, 1, Arguments::new().object(buffer).int(0).int(0))
            .unwrap();
        client.send(surface, 6, Arguments::new()).unwrap();
    };
    let shown = |surface: u32| {
        server
            .surfaces
            .locked()
            .iter()
            .find(|s| s.client_id == APP && s.surface_id == surface)
            .map(|s| (s.x, s.y, s.width, s.height, s.anchor.map(|a| a.z)))
    };
    attach(&mut client, SURFACE, 52);
    client
        .send(COMPOSITOR, 0, Arguments::new().new_id(CHILD))
        .unwrap();
    let args = Arguments::new()
        .new_id(SUBSURFACE)
        .object(CHILD)
        .object(SURFACE);
    client.send(SUBCOMPOSITOR, 1, args).unwrap();
    client
        .send(SUBSURFACE, 1, Arguments::new().int(10).int(20))
        .unwrap();
    sync(&mut client, 80);
    let (parent_x, parent_y, ..) = shown(SURFACE).unwrap();

    // The child's commits wait for its parent's; the buffer a later one
    // replaces goes straight back.
    attach(&mut client, CHILD, 53);
    attach(&mut client, CHILD, 54);
    let events = sync(&mut client, 81);
    assert_eq!(shown(CHILD), None);
    assert!(events.iter().any(|e| (e.sender_id, e.opcode) == (53, 0)));
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    let events = sync(&mut client, 82);
    assert!(events.iter().any(|e| (e.sender_id, e.opcode) == (54, 0)));
    assert_eq!(
        shown(CHILD),
        Some((parent_x + 10, parent_y + 20, 2, 1, Some(1)))
    );

    // Position and stacking also wait for the parent.
    client
        .send(SUBSURFACE, 1, Arguments::new().int(4).int(5))
        .unwrap();
    client
        .send(SUBSURFACE, 3, Arguments::new().object(SURFACE))
        .unwrap();
    sync(&mut client, 83);
    assert_eq!(shown(CHILD).unwrap().4, Some(1));
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(&mut client, 84);
    assert_eq!(
        shown(CHILD),
        Some((parent_x + 4, parent_y + 5, 2, 1, Some(-1)))
    );
    let shown_order = server.surfaces();
    let order: Vec<u32> = shown_order
        .iter()
        .filter(|s| s.client_id == APP)
        .map(|s| s.surface_id)
        .collect();
    assert_eq!(order, [CHILD, SURFACE]);

    // Desynchronized, its commits show at once.
    client.send(SUBSURFACE, 5, Arguments::new()).unwrap();
    attach(&mut client, CHILD, 55);
    sync(&mut client, 85);
    assert_eq!(shown(CHILD).unwrap().2, 1);
    // Destroying the subsurface unmaps the surface.
    client.send(SUBSURFACE, 0, Arguments::new()).unwrap();
    sync(&mut client, 86);
    assert_eq!(shown(CHILD), None);
    drop(client);
    let _ = thread.join().unwrap();
}

/// Shows `SURFACE` with a 4x4 SHM buffer (binding `wl_shm` as 50).
fn map_app_surface(client: &mut Connection) {
    bind_more(client, &[("wl_shm", 1, 50)]);
    let file = super::tests::memfd().unwrap();
    file.set_len(64).unwrap();
    client
        .send_fd(50, 0, Arguments::new().new_id(51).int(64), file.as_fd())
        .unwrap();
    let args = Arguments::new()
        .new_id(52)
        .int(0)
        .int(4)
        .int(4)
        .int(16)
        .uint(0);
    client.send(51, 0, args).unwrap();
    client
        .send(SURFACE, 1, Arguments::new().object(52).int(0).int(0))
        .unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(client, 63);
}

#[test]
fn only_the_users_input_lets_a_window_take_the_focus() {
    const ACTIVATION: u32 = 64;
    const KEYBOARD: u32 = 65;
    let server = test_server(Vec::new());
    let (mut first, first_thread) = app(&server, APP);
    map_app_surface(&mut first);
    let (mut second, second_thread) = app(&server, APP + 1);
    map_app_surface(&mut second);
    assert_eq!(
        server.input.locked().keyboard_focus,
        Some((APP + 1, SURFACE))
    );
    // Role-less surfaces stand in for toplevels: the window manager gets
    // them by hand.
    for client in [APP, APP + 1] {
        let rect = crystal_renderer::Rect {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
        };
        let now = Instant::now();
        server
            .input
            .locked()
            .wm
            .insert_window((client, SURFACE), rect, (800, 600), (0, 0), now);
    }
    bind_more_activation(&mut first, ACTIVATION);
    let token = |client: &mut Connection, id: u32, serial: Option<u32>| {
        client
            .send(ACTIVATION, 1, Arguments::new().new_id(id))
            .unwrap();
        if let Some(serial) = serial {
            client
                .send(id, 0, Arguments::new().uint(serial).object(SEAT))
                .unwrap();
        }
        client.send(id, 3, Arguments::new()).unwrap();
        let done = sync(client, id + 1)
            .into_iter()
            .find(|event| (event.sender_id, event.opcode) == (id, 0))
            .unwrap();
        Reader::new(&done.body).string().unwrap().to_owned()
    };
    let activate = |client: &mut Connection, token: &str| {
        client
            .send(
                ACTIVATION,
                2,
                Arguments::new().string(token).object(SURFACE),
            )
            .unwrap();
        sync(client, 90);
    };
    let attention = |server: &InnerServer| {
        server
            .windows()
            .iter()
            .find(|window| (window.client_id, window.surface_id) == (APP, SURFACE))
            .unwrap()
            .attention
    };

    // A token asked for without the user's input only marks the window.
    let unearned = token(&mut first, 70, None);
    activate(&mut first, &unearned);
    assert_eq!(
        server.input.locked().keyboard_focus,
        Some((APP + 1, SURFACE))
    );
    assert!(attention(&server));
    // Nor does a made-up one do more.
    activate(&mut first, "crystal-act-7-1");
    assert_eq!(
        server.input.locked().keyboard_focus,
        Some((APP + 1, SURFACE))
    );

    // One asked for in answer to a key press it got, while it had the
    // keyboard, raises the window later.
    first
        .send(SEAT, 1, Arguments::new().new_id(KEYBOARD))
        .unwrap();
    first.register_fd_event(KEYBOARD, 0, 1);
    sync(&mut first, 72);
    set_keyboard_focus(&mut server.input.locked(), Some((APP, SURFACE)));
    assert!(!attention(&server));
    server.forward_input(InputEvent::Key {
        key: 30,
        pressed: true,
    });
    let press = sync(&mut first, 74)
        .into_iter()
        .find(|event| (event.sender_id, event.opcode) == (KEYBOARD, 3))
        .unwrap();
    let serial = Reader::new(&press.body).uint().unwrap();
    let earned = token(&mut first, 76, Some(serial));
    set_keyboard_focus(&mut server.input.locked(), Some((APP + 1, SURFACE)));
    activate(&mut first, &earned);
    assert_eq!(server.input.locked().keyboard_focus, Some((APP, SURFACE)));
    // A token works once.
    set_keyboard_focus(&mut server.input.locked(), Some((APP + 1, SURFACE)));
    activate(&mut first, &earned);
    assert_eq!(
        server.input.locked().keyboard_focus,
        Some((APP + 1, SURFACE))
    );
    drop(first);
    drop(second);
    let _ = first_thread.join().unwrap();
    let _ = second_thread.join().unwrap();
}

/// Binds `xdg_activation_v1` as `id` through a third registry (object 66).
fn bind_more_activation(client: &mut Connection, id: u32) {
    client.send(1, 1, Arguments::new().new_id(66)).unwrap();
    let name = sync(client, 67)
        .into_iter()
        .filter(|event| event.sender_id == 66)
        .find_map(|event| {
            let mut reader = Reader::new(&event.body);
            let name = reader.uint().ok()?;
            (reader.string().ok()? == "xdg_activation_v1").then_some(name)
        })
        .unwrap();
    let args = Arguments::new()
        .uint(name)
        .string("xdg_activation_v1")
        .uint(1)
        .new_id(id);
    client.send(66, 0, args).unwrap();
}

#[test]
fn constraints_keep_the_pointer_in_their_region_and_hand_it_back() {
    const CONSTRAINTS: u32 = 68;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    bind_through(
        &mut client,
        66,
        &[("zwp_pointer_constraints_v1", 1, CONSTRAINTS)],
    );
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (s.x, s.y))
        .unwrap();
    let (fx, fy) = (f64::from(x), f64::from(y));
    // The pointer over the window's top-left pixel.
    server.forward_input(InputEvent::PointerMotion { x: fx, y: fy });
    sync(&mut client, 90);
    let events = |client: &mut Connection, id: u32, callback: u32| -> Vec<u16> {
        sync(client, callback)
            .into_iter()
            .filter(|event| event.sender_id == id)
            .map(|event| event.opcode)
            .collect()
    };

    // A confinement to the window's right half waits until the pointer
    // gets there, then holds it there.
    client
        .send(COMPOSITOR, 1, Arguments::new().new_id(80))
        .unwrap();
    client
        .send(80, 1, Arguments::new().int(2).int(0).int(2).int(4))
        .unwrap();
    let args = Arguments::new()
        .new_id(81)
        .object(SURFACE)
        .object(POINTER)
        .object(80)
        .uint(2);
    client.send(CONSTRAINTS, 2, args).unwrap();
    assert!(events(&mut client, 81, 91).is_empty());
    assert_eq!(server.pointer_confinement(), None);
    server.forward_input(InputEvent::PointerMotion {
        x: fx + 3.0,
        y: fy + 1.0,
    });
    assert_eq!(events(&mut client, 81, 92), [0]);
    let right_half = Rect {
        x: x + 2,
        y,
        width: 2,
        height: 4,
    };
    assert_eq!(
        server.pointer_confinement().as_deref(),
        Some(&[right_half][..])
    );
    client.send(81, 0, Arguments::new()).unwrap();
    sync(&mut client, 93);
    assert_eq!(server.pointer_confinement(), None);

    // A lock that ends puts the pointer at its cursor position hint.
    let args = Arguments::new()
        .new_id(82)
        .object(SURFACE)
        .object(POINTER)
        .object(0)
        .uint(1);
    client.send(CONSTRAINTS, 1, args).unwrap();
    assert_eq!(events(&mut client, 82, 94), [0]);
    assert!(server.pointer_locked());
    client
        .send(82, 1, Arguments::new().int(256).int(512))
        .unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    client.send(82, 0, Arguments::new()).unwrap();
    sync(&mut client, 95);
    assert!(!server.pointer_locked());
    assert_eq!(server.take_pointer_warp(), Some((fx + 1.0, fy + 2.0)));
    assert_eq!(server.take_pointer_warp(), None);
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn a_rotated_buffer_shows_the_right_way_round() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(&mut client, &[("wl_shm", 1, 50)]);
    let mut file = super::tests::memfd().unwrap();
    let (a, b) = (0xff00_00aa_u32, 0xff00_00bb_u32);
    file.write_all(&[a.to_ne_bytes(), b.to_ne_bytes()].concat())
        .unwrap();
    client
        .send_fd(50, 0, Arguments::new().new_id(51).int(8), file.as_fd())
        .unwrap();
    let args = Arguments::new()
        .new_id(52)
        .int(0)
        .int(2)
        .int(1)
        .int(8)
        .uint(0);
    client.send(51, 0, args).unwrap();
    let shown = |server: &InnerServer| {
        server
            .surfaces
            .locked()
            .iter()
            .find(|s| s.client_id == APP && s.surface_id == SURFACE)
            .map(|s| (s.width, s.height, s.pixels.to_vec()))
            .unwrap()
    };
    let commit = |client: &mut Connection, transform: i32, callback: u32| {
        client
            .send(SURFACE, 7, Arguments::new().int(transform))
            .unwrap();
        client
            .send(SURFACE, 1, Arguments::new().object(52).int(0).int(0))
            .unwrap();
        client.send(SURFACE, 6, Arguments::new()).unwrap();
        sync(client, callback);
    };
    // Drawn turned 90° counter-clockwise: shown upright, one wide.
    commit(&mut client, 1, 70);
    assert_eq!(shown(&server), (1, 2, vec![a, b]));
    // Flipped: mirrored back.
    commit(&mut client, 4, 71);
    assert_eq!(shown(&server), (2, 1, vec![b, a]));
    commit(&mut client, 0, 72);
    assert_eq!(shown(&server), (2, 1, vec![a, b]));
    // Not a transform.
    client.send(SURFACE, 7, Arguments::new().int(8)).unwrap();
    assert!(thread.join().unwrap().is_err());
}

#[test]
fn a_release_callback_says_when_the_buffer_is_free_and_wl_fixes_frees_registries() {
    const COMPOSITOR_V7: u32 = 53;
    const FIXES: u32 = 54;
    const RELEASED: u32 = 56;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(
        &mut client,
        &[
            ("wl_shm", 1, 50),
            ("wl_compositor", 7, COMPOSITOR_V7),
            ("wl_fixes", 2, FIXES),
        ],
    );
    let file = super::tests::memfd().unwrap();
    file.set_len(64).unwrap();
    client
        .send_fd(50, 0, Arguments::new().new_id(51).int(64), file.as_fd())
        .unwrap();
    let args = Arguments::new()
        .new_id(52)
        .int(0)
        .int(4)
        .int(4)
        .int(16)
        .uint(0);
    client.send(51, 0, args).unwrap();
    client
        .send(COMPOSITOR_V7, 0, Arguments::new().new_id(55))
        .unwrap();
    client
        .send(55, 1, Arguments::new().object(52).int(0).int(0))
        .unwrap();
    client
        .send(55, 11, Arguments::new().new_id(RELEASED))
        .unwrap();
    client.send(55, 6, Arguments::new()).unwrap();
    // An SHM buffer is copied at commit, so it is free at once.
    let events = sync(&mut client, 57);
    assert!(
        events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (RELEASED, 0))
    );
    assert!(events.iter().any(|e| (e.sender_id, e.opcode) == (52, 0)));

    // wl_fixes.destroy_registry lets the server forget a registry.
    client.send(FIXES, 1, Arguments::new().object(60)).unwrap();
    let deleted: Vec<u32> = sync(&mut client, 58)
        .into_iter()
        .filter(|e| (e.sender_id, e.opcode) == (1, 1))
        .map(|e| Reader::new(&e.body).uint().unwrap())
        .collect();
    assert!(deleted.contains(&60));

    // A release callback on a commit without a buffer is a protocol error.
    client.send(55, 11, Arguments::new().new_id(59)).unwrap();
    client.send(55, 6, Arguments::new()).unwrap();
    assert!(thread.join().unwrap().is_err());
}

/// An SHM buffer's release waits for the frame callback its commit asked
/// for, so a frame-paced client wakes once a frame. A commit without one,
/// or the next buffer's commit, releases it at once.
#[test]
fn shm_releases_go_out_with_the_frame_callback() {
    let server = test_server(Vec::new());
    let (mut client, _thread) = app(&server, APP);
    bind_more(&mut client, &[("wl_shm", 1, 50), ("wl_compositor", 4, 53)]);
    let file = super::tests::memfd().unwrap();
    file.set_len(128).unwrap();
    client
        .send_fd(50, 0, Arguments::new().new_id(51).int(128), file.as_fd())
        .unwrap();
    for (buffer, offset) in [(80, 0), (81, 64)] {
        let args = Arguments::new()
            .new_id(buffer)
            .int(offset)
            .int(4)
            .int(4)
            .int(16)
            .uint(0);
        client.send(51, 0, args).unwrap();
    }
    client.send(53, 0, Arguments::new().new_id(55)).unwrap();
    let commit = |client: &mut Connection, buffer: u32, frame: Option<u32>| {
        client
            .send(55, 1, Arguments::new().object(buffer).int(0).int(0))
            .unwrap();
        if let Some(callback) = frame {
            client
                .send(55, 3, Arguments::new().new_id(callback))
                .unwrap();
        }
        client.send(55, 6, Arguments::new()).unwrap();
    };
    let released = |events: &[Message], buffer: u32| {
        events
            .iter()
            .position(|e| (e.sender_id, e.opcode) == (buffer, 0))
    };
    // Without a frame callback the buffer is free at once.
    commit(&mut client, 80, None);
    assert!(released(&sync(&mut client, 70), 80).is_some());
    // With one, it is released just before the callback is done.
    commit(&mut client, 80, Some(56));
    assert!(released(&sync(&mut client, 71), 80).is_none());
    server.presented();
    let mut events = Vec::new();
    while !events.iter().any(|e: &Message| e.sender_id == 56) {
        events.push(client.receive().unwrap());
    }
    let done = events.iter().position(|e| e.sender_id == 56).unwrap();
    assert!(released(&events, 80).is_some_and(|at| at < done));
    // The next buffer's commit frees the one held, so a double-buffered
    // client never runs out.
    commit(&mut client, 80, Some(57));
    commit(&mut client, 81, Some(58));
    let events = sync(&mut client, 72);
    assert!(released(&events, 80).is_some());
    assert!(released(&events, 81).is_none());
    // A destroyed buffer is never released.
    client.send(81, 0, Arguments::new()).unwrap();
    sync(&mut client, 73);
    server.presented();
    let mut events = Vec::new();
    while !events.iter().any(|e: &Message| e.sender_id == 58) {
        events.push(client.receive().unwrap());
    }
    assert!(released(&events, 81).is_none());
}

#[test]
fn pointer_warp_validates_bounds_and_notifies_version_11_pointers() {
    const SEAT_V11: u32 = 68;
    const POINTER_V11: u32 = 69;
    const WARP: u32 = 70;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    bind_through(
        &mut client,
        66,
        &[("wl_seat", 11, SEAT_V11), ("wp_pointer_warp_v1", 1, WARP)],
    );
    client
        .send(SEAT_V11, 0, Arguments::new().new_id(POINTER_V11))
        .unwrap();
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    server.forward_input(InputEvent::PointerMotion { x, y });
    let enter = sync(&mut client, 90)
        .into_iter()
        .find(|e| (e.sender_id, e.opcode) == (POINTER, 0))
        .unwrap();
    let serial = Reader::new(&enter.body).uint().unwrap();
    assert_eq!(server.input.locked().pointer_focus, Some((APP, SURFACE)));

    let warp = |client: &mut Connection, px: i32, py: i32, serial: u32, callback: u32| {
        let args = Arguments::new()
            .object(SURFACE)
            .object(POINTER)
            .int(px * 256)
            .int(py * 256)
            .uint(serial);
        client.send(WARP, 1, args).unwrap();
        sync(client, callback);
    };
    // A stale serial, or a point outside the 4x4 surface, is ignored.
    warp(&mut client, 1, 1, serial + 1, 91);
    warp(&mut client, 9, 1, serial, 92);
    assert_eq!(server.take_pointer_warp(), None);
    warp(&mut client, 2, 3, serial, 93);
    assert_eq!(server.take_pointer_warp(), Some((x + 2.0, y + 3.0)));
    let events = sync(&mut client, 94);
    let warp_events: Vec<&Message> = events
        .iter()
        .filter(|e| e.opcode == 11 && [POINTER, POINTER_V11].contains(&e.sender_id))
        .collect();
    assert_eq!(warp_events.len(), 1);
    assert_eq!(warp_events[0].sender_id, POINTER_V11);
    let mut reader = Reader::new(&warp_events[0].body);
    assert_eq!((reader.int().unwrap(), reader.int().unwrap()), (512, 768));
    assert!(
        events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (POINTER_V11, 5))
    );
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn touchpad_gestures_go_to_the_surface_under_the_pointer_without_pointer_frames() {
    use crystal_sys::input::Gesture;
    const GESTURES: u32 = 68;
    const SWIPE: u32 = 69;
    const HOLD: u32 = 70;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    bind_through(&mut client, 66, &[("zwp_pointer_gestures_v1", 3, GESTURES)]);
    client
        .send(GESTURES, 0, Arguments::new().new_id(SWIPE).object(POINTER))
        .unwrap();
    client
        .send(GESTURES, 3, Arguments::new().new_id(HOLD).object(POINTER))
        .unwrap();
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    server.forward_input(InputEvent::PointerMotion {
        x: x + 1.0,
        y: y + 1.0,
    });
    sync(&mut client, 90);
    for gesture in [
        // 3- and 4-finger swipes are handled by the compositor for workspaces
        // and overview; other finger counts pass through to the client.
        Gesture::SwipeBegin { fingers: 5 },
        Gesture::SwipeUpdate { dx: 1.5, dy: -2.0 },
        Gesture::SwipeEnd { cancelled: false },
        // Nobody asked for pinches.
        Gesture::PinchBegin { fingers: 2 },
        Gesture::PinchEnd { cancelled: false },
        Gesture::HoldBegin { fingers: 2 },
        Gesture::HoldEnd { cancelled: true },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    let events = sync(&mut client, 91);
    let of = |id: u32| -> Vec<&Message> { events.iter().filter(|e| e.sender_id == id).collect() };
    let swipe = of(SWIPE);
    assert_eq!(
        swipe.iter().map(|e| e.opcode).collect::<Vec<_>>(),
        [0, 1, 2]
    );
    let mut begin = Reader::new(&swipe[0].body);
    let _serial = begin.uint().unwrap();
    let _time = begin.uint().unwrap();
    assert_eq!((begin.uint().unwrap(), begin.uint().unwrap()), (SURFACE, 5));
    let mut update = Reader::new(&swipe[1].body);
    let _time = update.uint().unwrap();
    assert_eq!((update.int().unwrap(), update.int().unwrap()), (384, -512));
    let hold = of(HOLD);
    assert_eq!(hold.iter().map(|e| e.opcode).collect::<Vec<_>>(), [0, 1]);
    let mut end = Reader::new(&hold[1].body);
    let (_serial, _time) = (end.uint().unwrap(), end.uint().unwrap());
    assert_eq!(end.int().unwrap(), 1);
    assert!(of(POINTER).is_empty());
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn touch_delivers_frames_earns_activation_tokens_and_starts_drags() {
    const SEAT_V9: u32 = 68;
    const TOUCH: u32 = 69;
    const ACTIVATION: u32 = 70;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    bind_through(
        &mut client,
        66,
        &[
            ("wl_seat", 9, SEAT_V9),
            ("xdg_activation_v1", 1, ACTIVATION),
        ],
    );
    let capabilities = |events: &[Message]| -> Vec<u32> {
        events
            .iter()
            .filter(|e| (e.sender_id, e.opcode) == (SEAT_V9, 0))
            .map(|e| Reader::new(&e.body).uint().unwrap())
            .collect()
    };
    // A pointer and a keyboard, no touchscreen yet.
    assert_eq!(capabilities(&sync(&mut client, 89)), [3]);
    assert!(!server.wants_touch(x + 1.0, y + 1.0));

    server.set_touch_available(true);
    assert_eq!(capabilities(&sync(&mut client, 90)), [7]);

    client
        .send(SEAT_V9, 2, Arguments::new().new_id(TOUCH))
        .unwrap();
    sync(&mut client, 91);
    assert!(server.wants_touch(x + 1.0, y + 1.0));
    assert!(!server.wants_touch(x + 9.0, y + 1.0));
    for event in [
        InputEvent::TouchDown {
            id: 5,
            x: x + 1.0,
            y: y + 2.0,
        },
        InputEvent::TouchMotion {
            id: 5,
            x: x + 2.0,
            y: y + 2.0,
        },
        InputEvent::TouchFrame,
        InputEvent::TouchUp { id: 5 },
        InputEvent::TouchFrame,
        // Nothing changed: no frame.
        InputEvent::TouchFrame,
    ] {
        server.forward_input(event);
    }
    let events = sync(&mut client, 92);
    let touch: Vec<&Message> = events.iter().filter(|e| e.sender_id == TOUCH).collect();
    assert_eq!(
        touch.iter().map(|e| e.opcode).collect::<Vec<_>>(),
        [0, 2, 3, 1, 3]
    );
    let mut down = Reader::new(&touch[0].body);
    let (_serial, _time) = (down.uint().unwrap(), down.uint().unwrap());
    assert_eq!(down.uint().unwrap(), SURFACE);
    assert_eq!(
        (
            down.int().unwrap(),
            down.int().unwrap(),
            down.int().unwrap()
        ),
        (5, 256, 512)
    );

    // A finger down earns activation tokens and starts drags.
    server.forward_input(InputEvent::TouchDown {
        id: 5,
        x: x + 1.0,
        y: y + 1.0,
    });
    server.forward_input(InputEvent::TouchFrame);
    let down = sync(&mut client, 123)
        .into_iter()
        .find(|e| (e.sender_id, e.opcode) == (TOUCH, 0))
        .unwrap();
    let serial = Reader::new(&down.body).uint().unwrap();

    set_keyboard_focus(&mut server.input.locked(), Some((APP, SURFACE)));
    client
        .send(ACTIVATION, 1, Arguments::new().new_id(130))
        .unwrap();
    client
        .send(130, 0, Arguments::new().uint(serial).object(SEAT))
        .unwrap();
    client.send(130, 3, Arguments::new()).unwrap();
    let done = sync(&mut client, 131)
        .into_iter()
        .find(|e| (e.sender_id, e.opcode) == (130, 0))
        .unwrap();
    let token = Reader::new(&done.body).string().unwrap().to_owned();
    assert!(server.input.locked().activation_tokens.contains_key(&token));

    let source = |client: &mut Connection, id: u32| {
        client
            .send(DATA_MANAGER, 0, Arguments::new().new_id(id))
            .unwrap();
        client
            .send(id, 0, Arguments::new().string("text/plain"))
            .unwrap();
        client.send(id, 2, Arguments::new().uint(1)).unwrap();
    };
    let start = |client: &mut Connection, id: u32| {
        let args = Arguments::new()
            .object(id)
            .object(SURFACE)
            .object(0)
            .uint(serial);
        client.send(DATA_DEVICE, 0, args).unwrap();
    };
    // Another drag runs: this one is cancelled, and the client stays.
    server.clipboard.locked().drag = Some(DragDescriptor {
        source: None,
        origin_client: 9,
        origin_surface: 1,
        icon_surface: None,
        icon_offset: (0, 0),
        target: None,
        dropped: false,
        copy: false,
        toplevel: None,
    });
    source(&mut client, 140);
    start(&mut client, 140);
    let events = sync(&mut client, 141);
    assert!(events.iter().any(|e| (e.sender_id, e.opcode) == (140, 2)));
    assert_eq!(
        server
            .clipboard
            .locked()
            .drag
            .as_ref()
            .unwrap()
            .origin_client,
        9
    );
    server.clipboard.locked().drag = None;

    // The finger now drags the data: it moves the drag, lifting drops.
    source(&mut client, 142);
    start(&mut client, 142);
    sync(&mut client, 143);
    assert_eq!(
        server
            .clipboard
            .locked()
            .drag
            .as_ref()
            .map(|d| d.origin_client),
        Some(APP)
    );
    assert_eq!(server.input.locked().contact_drag, Some(Contact::Touch(5)));
    server.forward_input(InputEvent::TouchMotion {
        id: 5,
        x: x + 2.0,
        y: y + 3.0,
    });
    let input = server.input.locked();
    assert_eq!((input.pointer_x, input.pointer_y), (x + 2.0, y + 3.0));
    drop(input);
    server.forward_input(InputEvent::TouchUp { id: 5 });
    assert!(server.input.locked().contact_drag.is_none());
    assert!(
        server
            .clipboard
            .locked()
            .drag
            .as_ref()
            .is_none_or(|drag| drag.dropped)
    );

    // Released, the client gets clicks instead.
    client.send(TOUCH, 0, Arguments::new()).unwrap();
    sync(&mut client, 93);
    assert!(!server.wants_touch(x + 1.0, y + 1.0));
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn a_tablet_tool_announces_draws_and_shapes_the_cursor() {
    use crystal_renderer::icon::CursorShape;
    use crystal_sys::input::{TabletAxes, TabletEvent, TabletTool, TabletToolKind, tablet_axis};
    const MANAGER: u32 = 68;
    const TABLET_SEAT: u32 = 69;
    const SHAPES: u32 = 70;
    const DEVICE: u32 = 71;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    // Plugged in before anyone asked: told with the seat.
    server.forward_input(InputEvent::Tablet(TabletEvent::Added {
        device: 3,
        vendor: 0x056a,
        product: 0x0357,
    }));
    assert!(!server.wants_tablet(x + 1.0, y + 1.0));
    bind_through(
        &mut client,
        66,
        &[
            ("zwp_tablet_manager_v2", 2, MANAGER),
            ("wp_cursor_shape_manager_v1", 2, SHAPES),
        ],
    );
    client
        .send(
            MANAGER,
            0,
            Arguments::new().new_id(TABLET_SEAT).object(SEAT),
        )
        .unwrap();
    let events = sync(&mut client, 90);
    let added = events
        .iter()
        .find(|e| (e.sender_id, e.opcode) == (TABLET_SEAT, 0))
        .unwrap();
    let tablet = Reader::new(&added.body).uint().unwrap();
    let mut id = Reader::new(
        &events
            .iter()
            .find(|e| (e.sender_id, e.opcode) == (tablet, 1))
            .unwrap()
            .body,
    );
    assert_eq!((id.uint().unwrap(), id.uint().unwrap()), (0x056a, 0x0357));
    assert!(
        events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (tablet, 3))
    );
    assert!(server.wants_tablet(x + 1.0, y + 1.0));

    let tool = TabletTool {
        id: 1,
        kind: TabletToolKind::Pen,
        serial: 0x1234,
        hardware_id: 0,
        axes: tablet_axis::PRESSURE | tablet_axis::TILT,
    };
    let at = |dx: f64, pressure: f64, changed: u8| TabletAxes {
        x: x + dx,
        y: y + 2.0,
        pressure,
        changed,
        ..TabletAxes::default()
    };
    for event in [
        TabletEvent::Proximity {
            device: 3,
            tool,
            entered: true,
            axes: at(1.0, 0.0, 0),
        },
        TabletEvent::Tip {
            device: 3,
            tool,
            down: true,
            axes: at(1.0, 0.5, tablet_axis::PRESSURE),
        },
    ] {
        server.forward_input(InputEvent::Tablet(event));
    }
    let events = sync(&mut client, 91);
    let tool_added = events
        .iter()
        .find(|e| (e.sender_id, e.opcode) == (TABLET_SEAT, 1))
        .unwrap();
    let pen = Reader::new(&tool_added.body).uint().unwrap();
    let opcodes: Vec<u16> = events
        .iter()
        .filter(|e| e.sender_id == pen)
        .map(|e| e.opcode)
        .collect();
    // type, serial, capabilities (tilt, pressure), done; proximity_in,
    // motion, pressure, tilt, frame; motion, pressure, down, frame.
    assert_eq!(opcodes, [0, 1, 3, 3, 4, 6, 10, 11, 13, 18, 10, 11, 8, 18]);
    let of = |opcode: u16| {
        events
            .iter()
            .filter(|e| (e.sender_id, e.opcode) == (pen, opcode))
            .collect::<Vec<_>>()
    };
    let mut kind = Reader::new(&of(0)[0].body);
    assert_eq!(kind.uint().unwrap(), 0x140);
    let mut proximity = Reader::new(&of(6)[0].body);
    let serial = proximity.uint().unwrap();
    assert_eq!(
        (proximity.uint().unwrap(), proximity.uint().unwrap()),
        (tablet, SURFACE)
    );
    let mut motion = Reader::new(&of(10)[0].body);
    assert_eq!((motion.int().unwrap(), motion.int().unwrap()), (256, 512));
    let mut pressure = Reader::new(&of(11)[1].body);
    assert_eq!(pressure.uint().unwrap(), 32768);

    // Cursor shape while the pen is in proximity.
    client
        .send(SHAPES, 2, Arguments::new().new_id(DEVICE).object(pen))
        .unwrap();
    // ew_resize.
    client
        .send(DEVICE, 1, Arguments::new().uint(serial).uint(26))
        .unwrap();
    sync(&mut client, 92);
    assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);

    // Leaving proximity clears the pen's cursor shape and emits proximity_out + frame.
    server.forward_input(InputEvent::Tablet(TabletEvent::Proximity {
        device: 3,
        tool,
        entered: false,
        axes: at(1.0, 0.0, 0),
    }));
    assert_ne!(server.cursor_shape(), CursorShape::ResizeHorizontal);
    let out_events = sync(&mut client, 93);
    assert_eq!(
        out_events
            .iter()
            .filter(|e| e.sender_id == pen)
            .map(|e| e.opcode)
            .collect::<Vec<_>>(),
        [7, 18]
    );

    // Unplugged: the tablet object is told.
    server.forward_input(InputEvent::Tablet(TabletEvent::Removed { device: 3 }));
    let events = sync(&mut client, 94);
    assert!(
        events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (tablet, 4))
    );
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn xdg_output_reports_the_logical_geometry_and_ends_with_wl_output_done() {
    const OUTPUT: u32 = 50;
    const XDG_OUTPUT_MANAGER: u32 = 51;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(
        &mut client,
        &[
            ("wl_output", 4, OUTPUT),
            ("zxdg_output_manager_v1", 3, XDG_OUTPUT_MANAGER),
        ],
    );
    sync(&mut client, 62);
    client
        .send(
            XDG_OUTPUT_MANAGER,
            1,
            Arguments::new().new_id(52).object(OUTPUT),
        )
        .unwrap();
    let events: Vec<Message> = sync(&mut client, 63)
        .into_iter()
        .filter(|e| e.sender_id != 1)
        .collect();
    let kinds: Vec<(u32, u16)> = events.iter().map(|e| (e.sender_id, e.opcode)).collect();
    assert_eq!(kinds, [(52, 0), (52, 1), (52, 3), (52, 4), (OUTPUT, 2)]);
    let (width, height) = unpack_size(server.output_size.load(Ordering::Acquire));
    let mut size = Reader::new(&events[1].body);
    assert_eq!(
        (size.int().unwrap(), size.int().unwrap()),
        (width as i32, height as i32)
    );
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn fifo_and_commit_timing_hold_updates_until_their_frame_or_time() {
    const FIFO_MANAGER: u32 = 53;
    const TIMING_MANAGER: u32 = 54;
    const FIFO: u32 = 70;
    const TIMER: u32 = 71;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(
        &mut client,
        &[
            ("wl_shm", 1, 50),
            ("wp_fifo_manager_v1", 1, FIFO_MANAGER),
            ("wp_commit_timing_manager_v1", 1, TIMING_MANAGER),
        ],
    );
    // Buffers 80, 81, 82: one pixel each, coloured 1, 2, 3.
    let mut file = super::tests::memfd().unwrap();
    for colour in [1u32, 2, 3] {
        file.write_all(&(0xff00_0000 | colour).to_ne_bytes())
            .unwrap();
    }
    client
        .send_fd(50, 0, Arguments::new().new_id(51).int(12), file.as_fd())
        .unwrap();
    for (index, id) in [80, 81, 82].into_iter().enumerate() {
        let args = Arguments::new()
            .new_id(id)
            .int(index as i32 * 4)
            .int(1)
            .int(1)
            .int(4)
            .uint(0);
        client.send(51, 0, args).unwrap();
    }
    let args = |id: u32| Arguments::new().new_id(id).object(SURFACE);
    client.send(FIFO_MANAGER, 1, args(FIFO)).unwrap();
    client.send(TIMING_MANAGER, 1, args(TIMER)).unwrap();
    let shown = |server: &InnerServer| {
        server
            .surfaces
            .locked()
            .iter()
            .find(|s| s.client_id == APP && s.surface_id == SURFACE)
            .map(|s| s.pixels[0] & 0xff)
    };
    let fifo_commit = |client: &mut Connection, buffer: u32| {
        client
            .send(SURFACE, 1, Arguments::new().object(buffer).int(0).int(0))
            .unwrap();
        client
            .send(SURFACE, 9, Arguments::new().int(0).int(0).int(1).int(1))
            .unwrap();
        client.send(FIFO, 0, Arguments::new()).unwrap();
        client.send(FIFO, 1, Arguments::new()).unwrap();
        client.send(SURFACE, 6, Arguments::new()).unwrap();
    };

    // The first update sets a barrier; the next waits until a frame is
    // drawn, holding its buffer meanwhile.
    fifo_commit(&mut client, 80);
    fifo_commit(&mut client, 81);
    let events = sync(&mut client, 90);
    assert_eq!(shown(&server), Some(1));
    assert!(!events.iter().any(|e| (e.sender_id, e.opcode) == (81, 0)));
    server.presented();
    wait_until(|| shown(&server) == Some(2));
    let events = sync(&mut client, 91);
    assert!(events.iter().any(|e| (e.sender_id, e.opcode) == (81, 0)));

    // A target time holds the update until then.
    server.presented();
    let at = crystal_sys::time::monotonic() + Duration::from_millis(80);
    let timestamp = Arguments::new()
        .uint((at.as_secs() >> 32) as u32)
        .uint(at.as_secs() as u32)
        .uint(at.subsec_nanos());
    client.send(TIMER, 0, timestamp).unwrap();
    client
        .send(SURFACE, 1, Arguments::new().object(82).int(0).int(0))
        .unwrap();
    client
        .send(SURFACE, 9, Arguments::new().int(0).int(0).int(1).int(1))
        .unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(&mut client, 92);
    if crystal_sys::time::monotonic() < at {
        assert_eq!(shown(&server), Some(2));
    }
    wait_until(|| shown(&server) == Some(3));
    assert!(crystal_sys::time::monotonic() >= at);

    // A second fifo for the surface is a protocol error.
    client.send(FIFO_MANAGER, 1, args(72)).unwrap();
    assert!(thread.join().unwrap().is_err());
}

/// Makes `SURFACE` a mapped 4x4 toplevel, binding `xdg_wm_base` (50),
/// `wl_shm` (51), and `extra` (56) through registry 60.
fn map_toplevel(client: &mut Connection, extra: &str) {
    bind_more(
        client,
        &[("xdg_wm_base", 1, 50), ("wl_shm", 1, 51), (extra, 1, 56)],
    );
    client
        .send(50, 2, Arguments::new().new_id(54).object(SURFACE))
        .unwrap();
    client.send(54, 1, Arguments::new().new_id(55)).unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    let configure = sync(client, 62)
        .into_iter()
        .find(|e| (e.sender_id, e.opcode) == (54, 0))
        .unwrap();
    let serial = Reader::new(&configure.body).uint().unwrap();
    client.send(54, 4, Arguments::new().uint(serial)).unwrap();
    let file = super::tests::memfd().unwrap();
    file.set_len(64).unwrap();
    client
        .send_fd(51, 0, Arguments::new().new_id(52).int(64), file.as_fd())
        .unwrap();
    let args = Arguments::new()
        .new_id(53)
        .int(0)
        .int(4)
        .int(4)
        .int(16)
        .uint(0);
    client.send(52, 0, args).unwrap();
    client
        .send(SURFACE, 1, Arguments::new().object(53).int(0).int(0))
        .unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(client, 63);
}

#[test]
fn a_popup_grab_needs_a_real_serial_takes_the_keyboard_and_a_click_outside_ends_it() {
    const POSITIONER: u32 = 70;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_toplevel(&mut client, "wl_output");
    assert_eq!(server.input.locked().keyboard_focus, Some((APP, SURFACE)));
    client
        .send(50, 1, Arguments::new().new_id(POSITIONER))
        .unwrap();
    client
        .send(POSITIONER, 1, Arguments::new().int(4).int(4))
        .unwrap();
    let rect = Arguments::new().int(0).int(0).int(1).int(1);
    client.send(POSITIONER, 2, rect).unwrap();
    // A popup with surface `base`, xdg_surface `base + 1`, popup `base + 2`.
    let popup = |client: &mut Connection, base: u32, serial: u32| {
        client
            .send(COMPOSITOR, 0, Arguments::new().new_id(base))
            .unwrap();
        client
            .send(50, 2, Arguments::new().new_id(base + 1).object(base))
            .unwrap();
        let args = Arguments::new()
            .new_id(base + 2)
            .object(54)
            .object(POSITIONER);
        client.send(base + 1, 2, args).unwrap();
        let args = Arguments::new().object(SEAT).uint(serial);
        client.send(base + 2, 1, args).unwrap();
        client.send(base, 6, Arguments::new()).unwrap();
        sync(client, base + 10)
    };
    let done = |events: &[Message], popup: u32| {
        events.iter().any(|e| (e.sender_id, e.opcode) == (popup, 1))
    };

    // Serial 0 was never sent: dismissed at once.
    assert!(done(&popup(&mut client, 71, 0), 73));
    assert!(server.input.locked().popup_grabs.is_empty());

    let events = popup(&mut client, 81, 1);
    assert!(!done(&events, 83));
    let configure = events
        .iter()
        .find(|e| (e.sender_id, e.opcode) == (82, 0))
        .unwrap();
    let serial = Reader::new(&configure.body).uint().unwrap();
    client.send(82, 4, Arguments::new().uint(serial)).unwrap();
    client
        .send(81, 1, Arguments::new().object(53).int(0).int(0))
        .unwrap();
    client.send(81, 6, Arguments::new()).unwrap();
    sync(&mut client, 95);
    assert_eq!(server.input.locked().keyboard_focus, Some((APP, 81)));

    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    server.forward_input(InputEvent::PointerMotion {
        x: x + 200.0,
        y: y + 200.0,
    });
    for pressed in [true, false] {
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed,
        });
    }
    let events = sync(&mut client, 96);
    assert!(done(&events, 83));
    assert!(
        !events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (POINTER, 3))
    );
    assert_eq!(server.input.locked().keyboard_focus, Some((APP, SURFACE)));
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn a_fixed_size_toplevel_floats_in_tiling_mode_at_its_own_size() {
    let server = test_server(Vec::new());
    server.set_layout_mode(LayoutMode::Tiling);
    let (mut client, thread) = app(&server, APP);
    bind_more(&mut client, &[("xdg_wm_base", 1, 50)]);
    client
        .send(50, 2, Arguments::new().new_id(54).object(SURFACE))
        .unwrap();
    client.send(54, 1, Arguments::new().new_id(55)).unwrap();
    // set_max_size, set_min_size: a dialog that cannot be resized.
    client
        .send(55, 7, Arguments::new().int(40).int(30))
        .unwrap();
    client
        .send(55, 8, Arguments::new().int(40).int(30))
        .unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    let events = sync(&mut client, 62);
    let configure = events
        .iter()
        .find(|e| (e.sender_id, e.opcode) == (55, 0))
        .unwrap();
    let mut reader = Reader::new(&configure.body);
    // Its own size, not a tile.
    assert_eq!((reader.int().unwrap(), reader.int().unwrap()), (40, 30));
    let states: Vec<u32> = reader
        .array()
        .unwrap()
        .chunks_exact(4)
        .map(|state| u32::from_ne_bytes(state.try_into().unwrap()))
        .collect();
    assert!(
        states.iter().all(|state| !(5..=8).contains(state)),
        "{states:?}"
    );
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn an_imported_toplevel_parents_another_clients_window_until_unexported() {
    let server = test_server(Vec::new());
    let (mut exporter, exporter_thread) = app(&server, APP);
    map_toplevel(&mut exporter, "zxdg_exporter_v2");
    let (mut importer, importer_thread) = app(&server, APP + 1);
    map_toplevel(&mut importer, "zxdg_importer_v2");
    let parent = |server: &InnerServer| {
        server
            .input
            .locked()
            .wm
            .window((APP + 1, SURFACE))
            .unwrap()
            .parent
    };

    exporter
        .send(56, 1, Arguments::new().new_id(57).object(SURFACE))
        .unwrap();
    let handle = sync(&mut exporter, 70)
        .into_iter()
        .find(|e| (e.sender_id, e.opcode) == (57, 0))
        .unwrap();
    let handle = Reader::new(&handle.body).string().unwrap().to_owned();
    assert_eq!(handle.len(), 32);
    importer
        .send(56, 1, Arguments::new().new_id(57).string(&handle))
        .unwrap();
    // While the exported window is the importer's dialog, it cannot become
    // the importer's parent: that would be a loop.
    let transient = |parent| {
        let mut input = server.input.locked();
        input.wm.set_transient((APP, SURFACE), parent, false);
    };
    transient(Some((APP + 1, SURFACE)));
    importer
        .send(57, 1, Arguments::new().object(SURFACE))
        .unwrap();
    sync(&mut importer, 69);
    assert_eq!(parent(&server), None);
    transient(None);
    importer
        .send(57, 1, Arguments::new().object(SURFACE))
        .unwrap();
    let events = sync(&mut importer, 70);
    assert!(!events.iter().any(|e| e.sender_id == 57));
    assert_eq!(parent(&server), Some((APP, SURFACE)));

    // A made-up handle is destroyed at once.
    importer
        .send(56, 1, Arguments::new().new_id(58).string("nope"))
        .unwrap();
    let events = sync(&mut importer, 71);
    assert!(events.iter().any(|e| (e.sender_id, e.opcode) == (58, 0)));

    // Unexporting ends the relation.
    exporter.send(57, 0, Arguments::new()).unwrap();
    sync(&mut exporter, 71);
    let mut destroyed = false;
    wait_until(|| {
        destroyed |= sync(&mut importer, 72)
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (57, 0));
        destroyed
    });
    assert_eq!(parent(&server), None);
    drop(exporter);
    drop(importer);
    let _ = exporter_thread.join().unwrap();
    let _ = importer_thread.join().unwrap();
}

#[test]
fn an_xdg_session_has_an_unguessable_id_and_one_holder() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_toplevel(&mut client, "xdg_session_manager_v1");
    let args = Arguments::new().new_id(57).uint(1).optional_string(None);
    client.send(56, 1, args).unwrap();
    let created = sync(&mut client, 70)
        .into_iter()
        .find(|e| (e.sender_id, e.opcode) == (57, 0))
        .unwrap();
    let session = Reader::new(&created.body).string().unwrap().to_owned();
    assert_eq!(session.len(), "crystal-".len() + 32);
    let args = Arguments::new().new_id(58).object(55).string("main");
    client.send(57, 2, args).unwrap();
    client
        .send(58, 1, Arguments::new().string("editor"))
        .unwrap();
    sync(&mut client, 71);
    let binding = |server: &InnerServer| {
        server
            .input
            .locked()
            .session_bindings
            .get(&(APP, SURFACE))
            .cloned()
    };
    assert_eq!(binding(&server), Some((session.clone(), "editor".into())));
    // remove_toplevel forgets it.
    client
        .send(57, 4, Arguments::new().string("editor"))
        .unwrap();
    sync(&mut client, 72);
    assert_eq!(binding(&server), None);

    // Another app may not take the session while this one holds it.
    let (mut other, other_thread) = app(&server, APP + 1);
    bind_more(&mut other, &[("xdg_session_manager_v1", 1, 50)]);
    let args = Arguments::new().new_id(51).uint(2).string(&session);
    other.send(50, 1, args).unwrap();
    assert!(other_thread.join().unwrap().is_err());

    // xdg_toplevel_session_v1 has no error enum: a bad rename is raised
    // on its xdg_session_v1.
    client.send(58, 1, Arguments::new().string("")).unwrap();
    let (object, code, _) = display_error(&mut client);
    assert_eq!((object, code), (57, error::SESSION_INVALID_NAME));
    assert!(thread.join().unwrap().is_err());
}

#[test]
fn a_blur_region_becomes_glass_behind_the_surface_on_commit() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    bind_through(
        &mut client,
        66,
        &[("ext_background_effect_manager_v1", 1, 68)],
    );
    let capabilities = sync(&mut client, 90)
        .into_iter()
        .find(|e| e.sender_id == 68)
        .unwrap();
    assert_eq!(Reader::new(&capabilities.body).uint().unwrap(), 1);
    client
        .send(68, 1, Arguments::new().new_id(69).object(SURFACE))
        .unwrap();
    client
        .send(COMPOSITOR, 1, Arguments::new().new_id(80))
        .unwrap();
    client
        .send(80, 1, Arguments::new().int(1).int(1).int(2).int(3))
        .unwrap();
    client.send(69, 1, Arguments::new().object(80)).unwrap();
    let glass = |server: &InnerServer| {
        server
            .surfaces
            .locked()
            .iter()
            .find(|s| s.client_id == APP && s.surface_id == SURFACE)
            .map(|s| s.glass_regions.iter().map(|g| g.rect).collect::<Vec<_>>())
            .unwrap()
    };
    sync(&mut client, 91);
    assert!(glass(&server).is_empty());
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(&mut client, 92);
    let rect = Rect {
        x: 1,
        y: 1,
        width: 2,
        height: 3,
    };
    assert_eq!(glass(&server), [rect]);
    // Destroying the object takes the blur away with the next commit.
    client.send(69, 0, Arguments::new()).unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(&mut client, 93);
    assert!(glass(&server).is_empty());
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn color_representation_offers_premultiplied_rgb_only() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(
        &mut client,
        &[("wp_color_representation_manager_v1", 1, 50)],
    );
    let offered: Vec<(u16, Vec<u8>)> = sync(&mut client, 62)
        .into_iter()
        .filter(|e| e.sender_id == 50)
        .map(|e| (e.opcode, e.body))
        .collect();
    let one = 1u32.to_ne_bytes();
    assert_eq!(
        offered,
        [
            (0, 0u32.to_ne_bytes().to_vec()),
            (1, [one, one].concat()),
            (2, Vec::new()),
        ]
    );
    client
        .send(50, 1, Arguments::new().new_id(51).object(SURFACE))
        .unwrap();
    client.send(51, 1, Arguments::new().uint(0)).unwrap();
    client
        .send(51, 2, Arguments::new().uint(1).uint(1))
        .unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(&mut client, 63);
    // Destroying it hands the ID back, so the client can make another.
    client.send(51, 0, Arguments::new()).unwrap();
    let deleted = sync(&mut client, 64)
        .into_iter()
        .any(|e| (e.sender_id, e.opcode, e.body) == (1, 1, 51u32.to_ne_bytes().to_vec()));
    assert!(deleted, "no delete_id for the colour representation");
    client
        .send(50, 1, Arguments::new().new_id(51).object(SURFACE))
        .unwrap();
    sync(&mut client, 65);
    // Straight alpha was not offered.
    client.send(51, 1, Arguments::new().uint(2)).unwrap();
    assert!(thread.join().unwrap().is_err());
}

/// A shell action naming a window that has just closed is ignored, not a
/// protocol error that would take the taskbar down.
#[test]
fn a_shell_action_on_a_closed_window_keeps_the_shell_connected() {
    let server = test_server(Vec::new());
    let (mut shell, thread) = connect(&server, SHELL_CLIENT);
    let names = globals(&mut shell);
    bind(
        &mut shell,
        &names,
        "crystal_shell_v1",
        protocol::CRYSTAL_SHELL_VERSION,
        20,
    );
    for opcode in [
        protocol::SHELL_REQ_ACTIVATE,
        protocol::SHELL_REQ_MINIMIZE,
        protocol::SHELL_REQ_CLOSE,
    ] {
        shell
            .send(
                20,
                opcode,
                Arguments::new().uint(APP as u32).uint(0).uint(1),
            )
            .unwrap();
    }
    // A protocol error would end the connection before the sync reply.
    let events = sync(&mut shell, 21);
    let error = |event: &&Message| (event.sender_id, event.opcode) == (1, 0);
    assert!(!events.iter().any(|event| error(&event)), "{events:?}");
    drop(shell);
    let _ = thread.join().unwrap();
}

/// A client cannot pile up descriptors: past the cap, one more pool ends
/// its connection. Buffers share their pool's descriptor.
#[test]
fn a_client_cannot_hold_unbounded_descriptors() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(&mut client, &[("wl_shm", 1, 50)]);
    let file = super::tests::memfd().unwrap();
    file.set_len(64).unwrap();
    let first = 1000;
    let pools = MAX_DESCRIPTOR_OBJECTS as u32 - 1;
    for pool in 0..pools {
        let args = Arguments::new().new_id(first + pool).int(64);
        client.send_fd(50, 0, args, file.as_fd()).unwrap();
        if pool % 64 == 63 {
            sync(&mut client, 900);
        }
    }
    // The last one allowed is a buffer of the first pool.
    let args = Arguments::new()
        .new_id(first + pools)
        .int(0)
        .int(4)
        .int(4)
        .int(16)
        .uint(0);
    client.send(first, 0, args).unwrap();
    sync(&mut client, 901);
    let args = Arguments::new().new_id(first + pools + 1).int(64);
    client.send_fd(50, 0, args, file.as_fd()).unwrap();
    client.send(1, 0, Arguments::new().new_id(902)).unwrap();
    while let Ok(event) = client.receive() {
        assert_ne!(event.sender_id, 902, "the pool past the cap was accepted");
    }
    let error = thread.join().unwrap().unwrap_err();
    assert!(error.to_string().contains("descriptor limit"), "{error}");
}

/// A destroyed surface's per-surface objects go inert: a new surface that
/// reuses its ID gets fresh ones without "already has" errors, and the old
/// viewport refuses requests.
#[test]
fn per_surface_objects_die_with_their_surface() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    bind_more(
        &mut client,
        &[
            ("wp_viewporter", 1, 50),
            ("wp_fractional_scale_manager_v1", 1, 51),
            ("zwp_keyboard_shortcuts_inhibit_manager_v1", 1, 52),
            ("wp_color_manager_v1", 1, 53),
            ("zwp_pointer_constraints_v1", 1, 54),
        ],
    );
    let attach_all = |client: &mut Connection, first: u32| {
        let on_surface = |id: u32| Arguments::new().new_id(id).object(SURFACE);
        client.send(50, 1, on_surface(first)).unwrap();
        client.send(51, 1, on_surface(first + 1)).unwrap();
        client
            .send(52, 1, on_surface(first + 2).object(SEAT))
            .unwrap();
        client.send(53, 2, on_surface(first + 3)).unwrap();
        let lock = on_surface(first + 4).object(POINTER).object(0).uint(2);
        client.send(54, 1, lock).unwrap();
    };
    attach_all(&mut client, 70);
    sync(&mut client, 90);
    client.send(SURFACE, 0, Arguments::new()).unwrap();
    sync(&mut client, 91);
    // libwayland hands the freed ID to the next surface.
    client
        .send(COMPOSITOR, 0, Arguments::new().new_id(SURFACE))
        .unwrap();
    attach_all(&mut client, 80);
    let events = sync(&mut client, 92);
    assert!(
        !events.iter().any(|e| (e.sender_id, e.opcode) == (1, 0)),
        "{events:?}"
    );
    {
        let hub = server.input.locked();
        assert!(hub.shortcut_inhibitors.contains(&(APP, SURFACE)));
    }
    // The old viewport has no surface left to act on.
    client
        .send(70, 2, Arguments::new().int(10).int(10))
        .unwrap();
    // The server may already have closed the connection over it.
    let _ = client.send(1, 0, Arguments::new().new_id(93));
    while let Ok(event) = client.receive() {
        assert_ne!(event.sender_id, 93, "the inert viewport was used");
    }
    let error = thread.join().unwrap().unwrap_err();
    assert!(error.to_string().contains("no_surface"), "{error}");
}

#[test]
fn security_context_listeners_are_served_by_the_accept_loop_and_capped() {
    let dir = std::env::temp_dir().join(format!("crystal-sec-ctx-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = InnerServer::start(&dir).unwrap();
    let mut client = Connection::connect(&dir.join(server.display_name())).unwrap();
    let names = globals(&mut client);
    const MANAGER: u32 = 10;
    bind(
        &mut client,
        &names,
        "wp_security_context_manager_v1",
        1,
        MANAGER,
    );
    let path = dir.join("sandbox");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let (close_read, close_write) = nonblocking_read_pipe().unwrap();
    let commit = |client: &mut Connection, context: u32| {
        // The descriptors queue in order: listen_fd rides on a sync.
        client
            .send_fd(
                1,
                0,
                Arguments::new().new_id(context + 100),
                listener.as_fd(),
            )
            .unwrap();
        client
            .send_fd(
                MANAGER,
                1,
                Arguments::new().new_id(context),
                close_read.as_fd(),
            )
            .unwrap();
        client
            .send(context, 2, Arguments::new().string("org.example.App"))
            .unwrap();
        client.send(context, 4, Arguments::new()).unwrap();
    };
    for context in 0..globals::MAX_SANDBOX_LISTENERS_PER_CLIENT as u32 {
        commit(&mut client, 20 + context);
    }
    sync(&mut client, 60);
    wait_until(|| server.sandbox.live() == globals::MAX_SANDBOX_LISTENERS_PER_CLIENT);

    // A connection through the listener is served, sandboxed.
    let mut sandboxed = Connection::connect(&path).unwrap();
    let offered = globals(&mut sandboxed);
    assert!(offered.contains_key("wl_compositor"));
    assert!(!offered.contains_key("wp_security_context_manager_v1"));

    // One more than the cap is refused.
    commit(&mut client, 40);
    client.send(1, 0, Arguments::new().new_id(61)).unwrap();
    let answered = std::iter::from_fn(|| client.receive().ok()).any(|event| event.sender_id == 61);
    assert!(!answered, "the fifth context disconnects the client");

    // Closing close_fd retires every listener.
    drop(close_write);
    wait_until(|| server.sandbox.live() == 0);
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `wl_display.error` the server sent before closing: object, code,
/// and message.
fn display_error(client: &mut Connection) -> (u32, u32, String) {
    loop {
        let event = client.receive().unwrap();
        if (event.sender_id, event.opcode) == (1, 0) {
            let mut reader = Reader::new(&event.body);
            return (
                reader.uint().unwrap(),
                reader.uint().unwrap(),
                reader.string().unwrap().to_owned(),
            );
        }
    }
}

/// A protocol error reaches the client before the connection closes: on
/// the object, with its interface's code, or on `wl_display` as
/// `invalid_method` naming the object when no code fits.
#[test]
fn protocol_errors_name_the_object_the_code_and_the_reason() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    client.send(SURFACE, 8, Arguments::new().int(0)).unwrap();
    let error = display_error(&mut client);
    assert_eq!(error, (SURFACE, 0, "invalid buffer scale".to_owned()));
    assert!(thread.join().unwrap().is_err());

    // wl_compositor 4: wl_surface.offset (version 5) does not exist.
    let (mut client, thread) = app(&server, APP + 1);
    client
        .send(SURFACE, 10, Arguments::new().int(1).int(1))
        .unwrap();
    let (object, code, message) = display_error(&mut client);
    assert_eq!((object, code), (1, error::DISPLAY_INVALID_METHOD));
    assert!(message.starts_with("wl_surface@16: "), "{message}");
    assert!(message.contains("needs version 5"), "{message}");
    assert!(thread.join().unwrap().is_err());

    // From version 5 an offset goes through wl_surface.offset.
    let (mut client, thread) = app(&server, APP + 2);
    bind_more(&mut client, &[("wl_compositor", 5, 100)]);
    client.send(100, 0, Arguments::new().new_id(101)).unwrap();
    client
        .send(101, 1, Arguments::new().object(0).int(1).int(0))
        .unwrap();
    let (object, code, _) = display_error(&mut client);
    assert_eq!((object, code), (101, error::SURFACE_INVALID_OFFSET));
    assert!(thread.join().unwrap().is_err());

    // `get_popup` raises `invalid_positioner` and `invalid_popup_parent` on
    // the xdg_wm_base that made the xdg_surface.
    for (app_id, complete, parent) in [(APP + 3, false, 0), (APP + 4, true, SURFACE)] {
        let (mut client, thread) = app(&server, app_id);
        bind_more(&mut client, &[("xdg_wm_base", 1, 50)]);
        client
            .send(50, 2, Arguments::new().new_id(54).object(SURFACE))
            .unwrap();
        client.send(50, 1, Arguments::new().new_id(55)).unwrap();
        if complete {
            // set_size, set_anchor_rect
            client
                .send(55, 1, Arguments::new().int(10).int(10))
                .unwrap();
            client
                .send(55, 2, Arguments::new().int(0).int(0).int(1).int(1))
                .unwrap();
        }
        client
            .send(54, 2, Arguments::new().new_id(56).object(parent).object(55))
            .unwrap();
        let (object, code, _) = display_error(&mut client);
        let expected = if complete {
            error::WM_BASE_INVALID_POPUP_PARENT
        } else {
            error::WM_BASE_INVALID_POSITIONER
        };
        assert_eq!((object, code), (50, expected));
        assert!(thread.join().unwrap().is_err());
    }

    // A global that does not exist at that version: invalid_object.
    let (mut client, thread) = app(&server, APP + 5);
    bind_more(&mut client, &[("wl_compositor", 99, 100)]);
    let (object, code, message) = display_error(&mut client);
    assert_eq!((object, code), (1, error::DISPLAY_INVALID_OBJECT));
    assert!(message.starts_with("wl_registry@60: "), "{message}");
    assert!(thread.join().unwrap().is_err());

    // A toplevel drag's source used as a selection: invalid_source on the
    // drag manager.
    let (mut client, thread) = app(&server, APP + 6);
    bind_more(&mut client, &[("xdg_toplevel_drag_manager_v1", 1, 100)]);
    client
        .send(DATA_MANAGER, 0, Arguments::new().new_id(101))
        .unwrap();
    client
        .send(100, 1, Arguments::new().new_id(102).object(101))
        .unwrap();
    client
        .send(DATA_DEVICE, 1, Arguments::new().object(101).uint(0))
        .unwrap();
    let (object, code, _) = display_error(&mut client);
    assert_eq!(
        (object, code),
        (100, error::TOPLEVEL_DRAG_MANAGER_INVALID_SOURCE)
    );
    assert!(thread.join().unwrap().is_err());
}

/// Firefox binds a data device per seat object: releasing one keeps the
/// client's clipboard.
#[test]
fn releasing_one_data_device_keeps_the_clipboard_of_the_others() {
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    client
        .send(DATA_MANAGER, 1, Arguments::new().new_id(100).object(SEAT))
        .unwrap();
    client.send(100, 2, Arguments::new()).unwrap();
    sync(&mut client, 101);
    assert!(server.clipboard.locked().devices.contains(&APP));
    client.send(DATA_DEVICE, 2, Arguments::new()).unwrap();
    sync(&mut client, 102);
    assert!(!server.clipboard.locked().devices.contains(&APP));
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn a_surface_is_on_the_outputs_of_the_displays_it_overlaps() {
    use crate::outputs::{HeadInfo, Layout, PlacedHead};
    const OUTPUT: u32 = 70;
    const SIDE_OUTPUT: u32 = 71;
    const FRACTIONAL_MANAGER: u32 = 82;
    const FRACTIONAL: u32 = 83;
    let server = test_server(Vec::new());
    let head = |name: &str, size, scale_120, logical| PlacedHead {
        info: HeadInfo::sized(name, size),
        scale_120,
        logical,
    };
    let side = crystal_renderer::Rect {
        x: 800,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let primary = crystal_renderer::Rect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    };
    server.set_heads(&Layout {
        heads: vec![
            head("eDP-1", (800, 600), 120, primary),
            head("HDMI-A-1", (3840, 2160), 240, side),
        ],
    });
    let (mut client, thread) = app(&server, APP);
    for (name, id) in [
        (GLOBAL_OUTPUT, OUTPUT),
        (GLOBAL_EXTRA_OUTPUT + 1, SIDE_OUTPUT),
    ] {
        let args = Arguments::new()
            .uint(name)
            .string("wl_output")
            .uint(4)
            .new_id(id);
        client.send(2, 0, args).unwrap();
    }
    map_app_surface(&mut client);
    bind_through(
        &mut client,
        80,
        &[("wp_fractional_scale_manager_v1", 1, FRACTIONAL_MANAGER)],
    );
    let args = Arguments::new().new_id(FRACTIONAL).object(SURFACE);
    client.send(FRACTIONAL_MANAGER, 1, args).unwrap();
    let surface_events = |events: Vec<Message>| -> Vec<(u32, u16, u32)> {
        events
            .into_iter()
            .filter(|event| [SURFACE, FRACTIONAL].contains(&event.sender_id))
            .map(|event| {
                let value = Reader::new(&event.body).uint().unwrap();
                (event.sender_id, event.opcode, value)
            })
            .collect()
    };
    // Shown on the primary, at its scale.
    assert_eq!(
        surface_events(sync(&mut client, 90)),
        [(FRACTIONAL, 0, 120)]
    );
    // Moved onto the other display: it leaves one output, enters the
    // other, and is asked for that display's scale.
    {
        let mut surfaces = server.surfaces.locked();
        let shown = surfaces
            .iter_mut()
            .find(|s| (s.client_id, s.surface_id) == (APP, SURFACE))
            .unwrap();
        shown.x = 900;
        update_surface_heads(&mut server.input.locked(), &surfaces);
    }
    assert_eq!(
        surface_events(sync(&mut client, 92)),
        [
            (SURFACE, 1, OUTPUT),
            (SURFACE, 0, SIDE_OUTPUT),
            (FRACTIONAL, 0, 240)
        ]
    );
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn shell_glass_takes_clicks_where_drawn_on_a_denser_buffer() {
    use super::input::opaque_at;
    // A 100x10 surface drawn at 200%: a 200x20 buffer, opaque only in
    // its bottom half (a taskbar's glass under a transparent margin).
    let mut glass = super::input_method_tests::snapshot(APP, 1, 1000, 500);
    glass.argb = true;
    (glass.width, glass.height) = (100, 10);
    glass.buffer_size = (200, 20);
    glass.pixels = (0..200 * 20)
        .map(|index| if index / 200 >= 10 { 0xff00_0000 } else { 0 })
        .collect::<Vec<u32>>()
        .into();
    assert!(opaque_at(&glass, 1090.0, 508.0));
    assert!(!opaque_at(&glass, 1090.0, 502.0));
}

#[test]
fn each_display_and_the_surfaces_on_it_get_its_own_colour() {
    use super::color_management::OutputDescription;
    use crate::outputs::{HeadInfo, Layout, PlacedHead};
    const SIDE_OUTPUT: u32 = 71;
    const MANAGER: u32 = 81;
    const SIDE_COLOR: u32 = 84;
    const FEEDBACK: u32 = 85;
    let server = test_server(Vec::new());
    let head = |name: &str, logical| PlacedHead {
        info: HeadInfo::sized(name, (800, 600)),
        scale_120: 120,
        logical,
    };
    server.set_heads(&Layout {
        heads: vec![
            head(
                "eDP-1",
                crystal_renderer::Rect {
                    x: 0,
                    y: 0,
                    width: 800,
                    height: 600,
                },
            ),
            head(
                "HDMI-A-1",
                crystal_renderer::Rect {
                    x: 800,
                    y: 0,
                    width: 800,
                    height: 600,
                },
            ),
        ],
    });
    // The laptop panel stays SDR; the external display is in HDR.
    server.set_head_colors(vec![(
        "HDMI-A-1".into(),
        OutputDescription {
            hdr: true,
            max_nits: Some(486),
            ..OutputDescription::default()
        },
    )]);
    let (mut client, thread) = app(&server, APP);
    let args = Arguments::new()
        .uint(GLOBAL_EXTRA_OUTPUT + 1)
        .string("wl_output")
        .uint(4)
        .new_id(SIDE_OUTPUT);
    client.send(2, 0, args).unwrap();
    map_app_surface(&mut client);
    bind_through(&mut client, 80, &[("wp_color_manager_v1", 1, MANAGER)]);
    // The transfer function a description's information names.
    let transfer = |client: &mut Connection, description: u32, info: u32, callback: u32| {
        client
            .send(description, 1, Arguments::new().new_id(info))
            .unwrap();
        let events = sync(client, callback);
        let tf = events
            .iter()
            .find(|m| m.sender_id == info && m.opcode == 5)
            .expect("tf_named");
        Reader::new(&tf.body).uint().unwrap()
    };
    // The external display's output describes PQ.
    let args = Arguments::new().new_id(SIDE_COLOR).object(SIDE_OUTPUT);
    client.send(MANAGER, 1, args).unwrap();
    client
        .send(SIDE_COLOR, 1, Arguments::new().new_id(86))
        .unwrap();
    assert_eq!(transfer(&mut client, 86, 87, 88), 11);
    // A surface on the panel prefers sRGB…
    let args = Arguments::new().new_id(FEEDBACK).object(SURFACE);
    client.send(MANAGER, 3, args).unwrap();
    client
        .send(FEEDBACK, 1, Arguments::new().new_id(89))
        .unwrap();
    assert_eq!(transfer(&mut client, 89, 90, 91), 9);
    // …and PQ once moved onto the HDR display, which it is told of.
    {
        let mut surfaces = server.surfaces.locked();
        let shown = surfaces
            .iter_mut()
            .find(|s| (s.client_id, s.surface_id) == (APP, SURFACE))
            .unwrap();
        shown.x = 900;
        update_surface_heads(&mut server.input.locked(), &surfaces);
    }
    let events = sync(&mut client, 92);
    assert!(
        events
            .iter()
            .any(|m| m.sender_id == FEEDBACK && m.opcode == 0)
    );
    client
        .send(FEEDBACK, 1, Arguments::new().new_id(93))
        .unwrap();
    assert_eq!(transfer(&mut client, 93, 94, 95), 11);
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn frog_color_management_tracks_surface_display_and_sets_hdr_color() {
    use super::color_management::OutputDescription;
    use crate::outputs::{HeadInfo, Layout, PlacedHead};
    const FROG_FACTORY: u32 = 81;
    const FROG_SURFACE: u32 = 82;
    let server = test_server(Vec::new());
    // Enable GPU dmabuf support so frog_color_management_factory_v1 is offered.
    *server.gpu.dmabuf.locked() = Some(Arc::new(DmabufSupport {
        main_device: 0,
        formats: vec![(crystal_sys::gpu::Format::Abgr16161616f.fourcc(), 0)],
        scanout: Vec::new(),
        table: super::tests::memfd().unwrap(),
        syncobj: None,
    }));
    let head = |name: &str, logical| PlacedHead {
        info: HeadInfo::sized(name, (800, 600)),
        scale_120: 120,
        logical,
    };
    server.set_heads(&Layout {
        heads: vec![
            head(
                "eDP-1",
                crystal_renderer::Rect {
                    x: 0,
                    y: 0,
                    width: 800,
                    height: 600,
                },
            ),
            head(
                "HDMI-A-1",
                crystal_renderer::Rect {
                    x: 800,
                    y: 0,
                    width: 800,
                    height: 600,
                },
            ),
        ],
    });
    server.set_head_colors(vec![(
        "HDMI-A-1".into(),
        OutputDescription {
            hdr: true,
            max_nits: Some(486),
            max_fall_nits: Some(320),
            min_nits_10000: Some(50),
            ..OutputDescription::default()
        },
    )]);
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    bind_through(
        &mut client,
        80,
        &[("frog_color_management_factory_v1", 1, FROG_FACTORY)],
    );

    // Binding the frog surface on the SDR panel delivers gamma_22 with 0 max_lum.
    client
        .send(
            FROG_FACTORY,
            1,
            Arguments::new().object(SURFACE).new_id(FROG_SURFACE),
        )
        .unwrap();
    let events = sync(&mut client, 83);
    let preferred = events
        .iter()
        .find(|m| m.sender_id == FROG_SURFACE && m.opcode == 0)
        .expect("initial preferred_metadata");
    let mut reader = Reader::new(&preferred.body);
    assert_eq!(reader.uint().unwrap(), 2, "SDR prefers gamma_22");
    for _ in 0..8 {
        reader.uint().unwrap();
    }
    assert_eq!(reader.uint().unwrap(), 0, "SDR max_luminance is 0");

    // Moving the surface onto the HDR 4K screen sends ST2084 PQ metadata.
    {
        let mut surfaces = server.surfaces.locked();
        let shown = surfaces
            .iter_mut()
            .find(|s| (s.client_id, s.surface_id) == (APP, SURFACE))
            .unwrap();
        shown.x = 900;
        update_surface_heads(&mut server.input.locked(), &surfaces);
    }
    let events = sync(&mut client, 84);
    let preferred = events
        .iter()
        .find(|m| m.sender_id == FROG_SURFACE && m.opcode == 0)
        .expect("HDR preferred_metadata on move");
    let mut reader = Reader::new(&preferred.body);
    assert_eq!(reader.uint().unwrap(), 3, "HDR prefers st2084_pq");
    for _ in 0..8 {
        reader.uint().unwrap();
    }
    assert_eq!(reader.uint().unwrap(), 486, "HDR max_luminance");
    assert_eq!(reader.uint().unwrap(), 50, "HDR min_luminance");
    assert_eq!(reader.uint().unwrap(), 320, "HDR max_fall");

    // Setting scrgb_linear + HDR metadata commits Transfer::WindowsScrgb.
    client
        .send(FROG_SURFACE, 1, Arguments::new().uint(4))
        .unwrap();
    client
        .send(FROG_SURFACE, 2, Arguments::new().uint(1))
        .unwrap();
    client
        .send(
            FROG_SURFACE,
            4,
            Arguments::new()
                .uint(35_400)
                .uint(14_600)
                .uint(8_500)
                .uint(39_850)
                .uint(6_550)
                .uint(2_300)
                .uint(15_635)
                .uint(16_450)
                .uint(1000)
                .uint(50)
                .uint(750)
                .uint(300),
        )
        .unwrap();
    client.send(SURFACE, 6, Arguments::new()).unwrap();
    sync(&mut client, 85);
    {
        let surfaces = server.surfaces.locked();
        let shown = surfaces
            .iter()
            .find(|s| (s.client_id, s.surface_id) == (APP, SURFACE))
            .unwrap();
        assert_eq!(
            shown.color,
            Some(crate::desktop::SurfaceColor {
                transfer: crate::desktop::Transfer::WindowsScrgb,
                primaries: crate::desktop::ColorPrimaries::Srgb,
                max_nits: 750,
                reference_nits: 0,
            })
        );
    }
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn unplugging_a_display_moves_its_windows_without_crashing_wl_fixes_clients() {
    use super::color_management::OutputDescription;
    use crate::outputs::{HeadInfo, Layout, PlacedHead};
    const OUTPUT: u32 = 70;
    const SIDE_OUTPUT: u32 = 71;
    const FIXES: u32 = 72;
    const FRACTIONAL_MANAGER: u32 = 73;
    const FRACTIONAL: u32 = 74;
    const COLOR_MANAGER: u32 = 75;
    const SIDE_COLOR: u32 = 76;
    const FEEDBACK: u32 = 77;
    let server = test_server(Vec::new());
    server.set_output_geometry(800, 600, 120);
    let head = |name: &str, size, scale_120, logical| PlacedHead {
        info: HeadInfo::sized(name, size),
        scale_120,
        logical,
    };
    let primary = crystal_renderer::Rect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    };
    let side = crystal_renderer::Rect {
        x: 800,
        y: 0,
        width: 800,
        height: 600,
    };
    server.set_heads(&Layout {
        heads: vec![
            head("eDP-1", (800, 600), 120, primary),
            head("HDMI-A-1", (3840, 2160), 240, side),
        ],
    });
    server.set_head_colors(vec![(
        "HDMI-A-1".into(),
        OutputDescription {
            hdr: true,
            max_nits: Some(486),
            ..OutputDescription::default()
        },
    )]);
    let (mut client, thread) = app(&server, APP);
    for (name, id) in [
        (GLOBAL_OUTPUT, OUTPUT),
        (GLOBAL_EXTRA_OUTPUT + 1, SIDE_OUTPUT),
    ] {
        let args = Arguments::new()
            .uint(name)
            .string("wl_output")
            .uint(4)
            .new_id(id);
        client.send(2, 0, args).unwrap();
    }
    map_toplevel(&mut client, "wp_fractional_scale_manager_v1");
    bind_through(
        &mut client,
        80,
        &[
            ("wl_fixes", 2, FIXES),
            ("wp_fractional_scale_manager_v1", 1, FRACTIONAL_MANAGER),
            ("wp_color_manager_v1", 3, COLOR_MANAGER),
        ],
    );
    client
        .send(
            FRACTIONAL_MANAGER,
            1,
            Arguments::new().new_id(FRACTIONAL).object(SURFACE),
        )
        .unwrap();
    client
        .send(
            COLOR_MANAGER,
            1,
            Arguments::new().new_id(SIDE_COLOR).object(SIDE_OUTPUT),
        )
        .unwrap();
    client
        .send(
            COLOR_MANAGER,
            3,
            Arguments::new().new_id(FEEDBACK).object(SURFACE),
        )
        .unwrap();
    sync(&mut client, 81);

    // Move the window onto the external display's workspace (workspace 1).
    {
        let mut surfaces = server.surfaces.locked();
        let mut hub = server.input.locked();
        let reserved = (hub.reserved_top, hub.reserved_bottom);
        let id = (APP, SURFACE);
        hub.wm
            .move_to_workspace(id, 1, (800, 600), reserved, Instant::now());
        super::input::sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
    }
    let moved_events = sync(&mut client, 82);
    assert!(
        moved_events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (SURFACE, 0)
                && Reader::new(&e.body).uint().unwrap() == SIDE_OUTPUT),
        "window should enter the external display"
    );

    // Unplug the external display (HDMI-A-1).
    server.set_heads(&Layout {
        heads: vec![head("eDP-1", (800, 600), 120, primary)],
    });
    server.set_head_colors(Vec::new());

    let unplug_events = sync(&mut client, 83);
    let leave_pos = unplug_events
        .iter()
        .position(|e| {
            (e.sender_id, e.opcode) == (SURFACE, 1)
                && Reader::new(&e.body).uint().unwrap() == SIDE_OUTPUT
        })
        .expect("surface must leave the unplugged output");
    let enter_primary_pos = unplug_events
        .iter()
        .position(|e| {
            (e.sender_id, e.opcode) == (SURFACE, 0)
                && Reader::new(&e.body).uint().unwrap() == OUTPUT
        })
        .expect("surface must enter the remaining primary output");
    let global_remove_pos = unplug_events
        .iter()
        .position(|e| {
            (e.sender_id, e.opcode) == (2, 1)
                && Reader::new(&e.body).uint().unwrap() == GLOBAL_EXTRA_OUTPUT + 1
        })
        .expect("registry must remove the unplugged wl_output global");
    assert!(
        leave_pos < global_remove_pos && enter_primary_pos < global_remove_pos,
        "surface must leave dead output and enter primary before global_remove"
    );
    assert!(
        !unplug_events.iter().any(|e| {
            (e.sender_id, e.opcode) == (SURFACE, 0)
                && Reader::new(&e.body).uint().unwrap() == SIDE_OUTPUT
        }),
        "surface must never enter a dead unplugged output"
    );
    assert!(
        !unplug_events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (SIDE_COLOR, 0)),
        "dead ColorOutput must not emit image_description_changed after unplug"
    );
    assert!(
        unplug_events
            .iter()
            .any(|e| (e.sender_id, e.opcode) == (FRACTIONAL, 0)
                && Reader::new(&e.body).uint().unwrap() == 120),
        "surface must receive the remaining display's preferred scale"
    );
    assert!(
        unplug_events
            .iter()
            .any(|e| e.sender_id == FEEDBACK && (e.opcode == 0 || e.opcode == 1)),
        "surface feedback must update from HDR to the remaining SDR display"
    );

    // The window is now on the remaining display's active workspace and inside its bounds.
    {
        let surfaces = server.surfaces.locked();
        let shown = surfaces
            .iter()
            .find(|s| (s.client_id, s.surface_id) == (APP, SURFACE))
            .unwrap();
        assert_eq!(shown.workspace, 0);
        assert!(
            shown.x >= 0 && shown.x < 800,
            "window moved onto primary bounds, got x={}",
            shown.x
        );
    }

    // Modern libwayland / Chromium / GTK clients acknowledge global_remove via
    // wl_fixes v2 (once per registry that received it) and release the output:
    // the client must stay alive.
    let removals = unplug_events
        .iter()
        .filter(|e| e.opcode == 1 && e.body.len() == 4)
        .filter(|e| {
            [2, 60, 80].contains(&e.sender_id)
                && Reader::new(&e.body).uint().unwrap() == GLOBAL_EXTRA_OUTPUT + 1
        })
        .count();
    assert!(removals >= 1);
    for _ in 0..removals {
        client
            .send(FIXES, 2, Arguments::new().uint(GLOBAL_EXTRA_OUTPUT + 1))
            .unwrap();
    }
    client.send(SIDE_OUTPUT, 0, Arguments::new()).unwrap();
    let ack_events = sync(&mut client, 84);
    assert!(
        ack_events.iter().any(|e| (e.sender_id, e.opcode) == (1, 1)
            && Reader::new(&e.body).uint().unwrap() == SIDE_OUTPUT),
        "releasing the unplugged wl_output must succeed and emit delete_id"
    );

    // An extra ack_global_remove beyond what was withdrawn is still a protocol error.
    client
        .send(FIXES, 2, Arguments::new().uint(GLOBAL_EXTRA_OUTPUT + 1))
        .unwrap();
    assert!(thread.join().unwrap().is_err());
}

#[test]
fn single_poll_set_serves_public_sandboxed_and_attached_clients_concurrently() {
    let dir = std::env::temp_dir().join(format!("crystal-single-poll-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let server = InnerServer::start(&dir).unwrap();
    let socket = dir.join(server.display_name());

    // Attached trusted shell peer, two public clients, and a sandboxed client
    // are all served concurrently on InnerServer's single poll set.
    let (shell_server, shell_stream) = UnixStream::pair().unwrap();
    server.attach_shell(shell_server);
    let mut shell = Connection::from_stream(shell_stream).unwrap();
    let mut public_a = Connection::connect(&socket).unwrap();
    let mut public_bad = Connection::connect(&socket).unwrap();

    let shell_globals = globals(&mut shell);
    assert!(shell_globals.contains_key("crystal_shell_v1"));
    let public_globals = globals(&mut public_a);
    assert!(!public_globals.contains_key("crystal_shell_v1"));
    let _ = globals(&mut public_bad);

    // Commit a wp_security_context_v1 listener from public_a and connect a sandboxed client.
    const MANAGER: u32 = 10;
    bind(
        &mut public_a,
        &public_globals,
        "wp_security_context_manager_v1",
        1,
        MANAGER,
    );
    let sandbox_path = dir.join("sandbox-single-poll");
    let listener = UnixListener::bind(&sandbox_path).unwrap();
    let (close_read, close_write) = nonblocking_read_pipe().unwrap();
    public_a
        .send_fd(1, 0, Arguments::new().new_id(101), listener.as_fd())
        .unwrap();
    public_a
        .send_fd(MANAGER, 1, Arguments::new().new_id(20), close_read.as_fd())
        .unwrap();
    public_a
        .send(20, 2, Arguments::new().string("org.example.Sandboxed"))
        .unwrap();
    public_a.send(20, 4, Arguments::new()).unwrap();
    sync(&mut public_a, 102);
    wait_until(|| server.sandbox.live() == 1);

    let mut sandboxed = Connection::connect(&sandbox_path).unwrap();
    let sandboxed_globals = globals(&mut sandboxed);
    assert!(sandboxed_globals.contains_key("wl_compositor"));
    assert!(!sandboxed_globals.contains_key("wp_security_context_manager_v1"));
    assert!(!sandboxed_globals.contains_key("crystal_shell_v1"));

    // Trigger a protocol error on `public_bad` (invalid opcode on wl_display).
    let before_errors = server.protocol_errors.load(Ordering::Relaxed);
    public_bad.send(1, 99, Arguments::new()).unwrap();
    let (object, code, _) = display_error(&mut public_bad);
    assert_eq!((object, code), (1, error::DISPLAY_INVALID_METHOD));
    wait_until(|| server.protocol_errors.load(Ordering::Relaxed) > before_errors);

    // Every healthy peer stays alive and responsive on the same poll set.
    sync(&mut shell, 200);
    sync(&mut public_a, 201);
    sync(&mut sandboxed, 202);

    drop(close_write);
    wait_until(|| server.sandbox.live() == 0);
    drop(sandboxed);
    drop(public_a);
    drop(public_bad);
    drop(shell);
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn three_and_four_finger_touchpad_swipes_switch_workspaces_and_toggle_overview() {
    use crystal_sys::input::Gesture;
    const GESTURES: u32 = 68;
    const SWIPE: u32 = 69;
    let server = test_server(Vec::new());
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    bind_through(&mut client, 66, &[("zwp_pointer_gestures_v1", 3, GESTURES)]);
    client
        .send(GESTURES, 0, Arguments::new().new_id(SWIPE).object(POINTER))
        .unwrap();
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    server.forward_input(InputEvent::PointerMotion {
        x: x + 1.0,
        y: y + 1.0,
    });
    sync(&mut client, 90);

    assert_eq!(server.input.locked().active_workspace, 0);

    // 3-finger swipe left moves to the next workspace without forwarding to client.
    for gesture in [
        Gesture::SwipeBegin { fingers: 3 },
        Gesture::SwipeUpdate { dx: -30.0, dy: 2.0 },
        Gesture::SwipeUpdate {
            dx: -30.0,
            dy: -1.0,
        },
        Gesture::SwipeEnd { cancelled: false },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    assert_eq!(server.input.locked().active_workspace, 1);

    // 4-finger swipe right moves back to workspace 0.
    for gesture in [
        Gesture::SwipeBegin { fingers: 4 },
        Gesture::SwipeUpdate { dx: 60.0, dy: 0.0 },
        Gesture::SwipeEnd { cancelled: false },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    assert_eq!(server.input.locked().active_workspace, 0);

    // Cancelled 3-finger swipe does nothing.
    for gesture in [
        Gesture::SwipeBegin { fingers: 3 },
        Gesture::SwipeUpdate { dx: -80.0, dy: 0.0 },
        Gesture::SwipeEnd { cancelled: true },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    assert_eq!(server.input.locked().active_workspace, 0);

    // 3-finger swipe up opens overview; 4-finger swipe down closes it.
    for gesture in [
        Gesture::SwipeBegin { fingers: 3 },
        Gesture::SwipeUpdate { dx: 1.0, dy: -70.0 },
        Gesture::SwipeEnd { cancelled: false },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    assert!(server.input.locked().overview.is_some());

    // Horizontal 3-finger swipe inside overview steps workspace too.
    for gesture in [
        Gesture::SwipeBegin { fingers: 3 },
        Gesture::SwipeUpdate { dx: -70.0, dy: 0.0 },
        Gesture::SwipeEnd { cancelled: false },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    assert_eq!(server.input.locked().active_workspace, 1);
    assert!(server.input.locked().overview.is_some());

    for gesture in [
        Gesture::SwipeBegin { fingers: 4 },
        Gesture::SwipeUpdate { dx: 0.0, dy: 70.0 },
        Gesture::SwipeEnd { cancelled: false },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    assert!(server.input.locked().overview.is_none());

    // None of those compositor swipes leaked to the client's swipe object.
    let events = sync(&mut client, 91);
    assert!(
        !events.iter().any(|e| e.sender_id == SWIPE),
        "compositor-handled 3/4-finger swipes must not reach the client"
    );

    // When the focused surface inhibits compositor shortcuts, 3-finger swipes pass through.
    // Disable workspace slide animation so the return to workspace 0 settles immediately.
    {
        let mut surfaces = server.surfaces.locked();
        let mut hub = server.input.locked();
        let reserved = (hub.reserved_top, hub.reserved_bottom);
        hub.wm.set_animations_enabled(false);
        hub.wm
            .set_workspace(0, (800, 600), reserved, Instant::now());
        hub.active_workspace = 0;
        hub.shortcut_inhibitors.insert((APP, SURFACE));
        super::input::set_keyboard_focus(&mut hub, Some((APP, SURFACE)));
        super::input::sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
    }
    let (x, y) = server
        .surfaces
        .locked()
        .iter()
        .find(|s| s.client_id == APP && s.surface_id == SURFACE)
        .map(|s| (f64::from(s.x), f64::from(s.y)))
        .unwrap();
    server.forward_input(InputEvent::PointerMotion {
        x: x + 1.0,
        y: y + 1.0,
    });
    for gesture in [
        Gesture::SwipeBegin { fingers: 3 },
        Gesture::SwipeUpdate { dx: -60.0, dy: 0.0 },
        Gesture::SwipeEnd { cancelled: false },
    ] {
        server.forward_input(InputEvent::Gesture(gesture));
    }
    assert_eq!(server.input.locked().active_workspace, 0);
    let inhibited_events = sync(&mut client, 92);
    assert_eq!(
        inhibited_events
            .iter()
            .filter(|e| e.sender_id == SWIPE)
            .map(|e| e.opcode)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );

    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn phone_home_bar_and_switcher_handle_native_touch_without_pointer_emulation() {
    let server = test_server(Vec::new());
    server.set_output_size(390, 844);
    let (mut client, thread) = app(&server, APP);
    map_app_surface(&mut client);
    sync(&mut client, 90);

    assert!(server.is_phone());
    // Sync the mapped surface into the WM and place the pointer away from the bar.
    server.forward_input(InputEvent::PointerMotion { x: 100.0, y: 100.0 });
    assert!(server.home_bar_visible());
    let bar_y = 844.0 - 8.0;
    assert!(
        server.wants_touch(195.0, bar_y),
        "phone home bar must be claimed natively by touch"
    );

    // Cancel mid-swipe restores state without going home.
    server.forward_input(InputEvent::TouchDown {
        id: 1,
        x: 195.0,
        y: bar_y,
    });
    server.forward_input(InputEvent::TouchMotion {
        id: 1,
        x: 195.0,
        y: bar_y - 60.0,
    });
    assert!(server.input.locked().wm.phone_drag().is_some());
    server.forward_input(InputEvent::TouchCancel);
    assert!(server.input.locked().wm.phone_drag().is_none());
    assert!(server.home_bar_visible());

    // Short upward touch swipe goes home without moving the pointer.
    server.forward_input(InputEvent::TouchDown {
        id: 2,
        x: 195.0,
        y: bar_y,
    });
    server.forward_input(InputEvent::TouchMotion {
        id: 2,
        x: 195.0,
        y: bar_y - 80.0,
    });
    server.forward_input(InputEvent::TouchUp { id: 2 });
    assert!(server.input.locked().wm.phone_front().is_none());
    {
        let hub = server.input.locked();
        assert_eq!((hub.pointer_x, hub.pointer_y), (100.0, 100.0));
    }

    // Re-activate app and long upward touch swipe opens the app switcher.
    {
        let mut surfaces = server.surfaces.locked();
        let mut hub = server.input.locked();
        super::input::phone_activate(&mut hub, &mut surfaces, (APP, SURFACE));
    }
    assert!(server.home_bar_visible());
    server.forward_input(InputEvent::TouchDown {
        id: 3,
        x: 195.0,
        y: bar_y,
    });
    server.forward_input(InputEvent::TouchMotion {
        id: 3,
        x: 195.0,
        y: bar_y - 180.0,
    });
    server.forward_input(InputEvent::TouchUp { id: 3 });
    assert!(server.input.locked().switcher.is_some());
    assert!(
        server.wants_touch(195.0, 400.0),
        "phone switcher must take native touch"
    );

    // Tapping empty space at the top of the switcher goes home natively.
    server.forward_input(InputEvent::TouchDown {
        id: 4,
        x: 195.0,
        y: 10.0,
    });
    server.forward_input(InputEvent::TouchUp { id: 4 });
    assert!(server.input.locked().switcher.is_none());
    {
        let hub = server.input.locked();
        assert_eq!((hub.pointer_x, hub.pointer_y), (100.0, 100.0));
    }

    drop(client);
    let _ = thread.join().unwrap();
}
