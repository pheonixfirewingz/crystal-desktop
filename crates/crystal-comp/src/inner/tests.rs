use crate::sync::Locked;
/// Globals every client sees (the shell and dma-buf add one each).
const PUBLIC_GLOBALS: usize = 52;
/// Globals added when the GPU renderer is active (`zwp_linux_dmabuf_v1` and
/// `frog_color_management_factory_v1`).
const GPU_GLOBALS: usize = 2;
use super::clipboard::{CLIP_FILES, CLIP_IMAGE, descends_from, files_entry, image_entry};
use super::input::surface_stack_key;
use super::*;
use crate::overview as views;
use crystal_sys::fd::AsFd;
use std::io::{Read, Seek, SeekFrom, Write};

/// A 40×30 SHM buffer (offset by 2 rows in its pool) with `drawn`
/// pixels set to their index + 1.
fn trim_buffer(drawn: &[(usize, usize)]) -> Buffer {
    let (width, height) = (40usize, 30usize);
    let mut bytes = vec![0u8; (height + 2) * width * 4];
    for &(x, y) in drawn {
        let at = ((y + 2) * width + x) * 4;
        bytes[at..at + 4].copy_from_slice(&((y * width + x) as u32 + 1).to_ne_bytes());
    }
    let mut file = memfd().unwrap();
    file.write_all(&bytes).unwrap();
    Buffer {
        file: Arc::new(file),
        offset: 2 * width * 4,
        width: width as u32,
        height: height as u32,
        stride: width * 4,
        size: width * height * 4,
        argb: true,
    }
}

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn desktop_layer_keeps_only_its_drawn_part() {
    let full = rect(0, 0, 40, 30);
    let shape = (40, (0, 0));
    let buffer = trim_buffer(&[(5, 4), (9, 12)]);
    let (pixels, history, bounds) = read_trimmed(&buffer, shape, full, None, None).unwrap();
    assert_eq!(bounds, rect(5, 4, 5, 9));
    assert_eq!(pixels.len(), 45);
    assert_eq!(pixels[0], 4 * 40 + 5 + 1);
    assert_eq!(pixels[8 * 5 + 4], 12 * 40 + 9 + 1);

    // Drawing inside the box updates it in place.
    let buffer = trim_buffer(&[(5, 4), (9, 12), (7, 6)]);
    let previous = Some((Arc::clone(&pixels), history.clone(), bounds));
    let damage = Some(rect(6, 5, 10, 3));
    let (inside, inside_history, same) =
        read_trimmed(&buffer, shape, full, damage, previous).unwrap();
    assert_eq!(same, bounds);
    assert_eq!(inside[2 * 5 + 2], 6 * 40 + 7 + 1);
    assert_eq!(inside_history.since(&history), Some(rect(1, 1, 4, 3)));

    // Drawing outside it grows the box around the old contents.
    let buffer = trim_buffer(&[(5, 4), (9, 12), (30, 25)]);
    let previous = Some((pixels, history.clone(), bounds));
    let (grown, grown_history, wider) =
        read_trimmed(&buffer, shape, full, Some(rect(28, 20, 4, 8)), previous).unwrap();
    assert_eq!(wider, rect(5, 4, 26, 22));
    assert_eq!(grown.len(), 26 * 22);
    assert_eq!(grown[0], 4 * 40 + 5 + 1);
    assert_eq!(grown[21 * 26 + 25], 25 * 40 + 30 + 1);
    assert_eq!(grown_history.since(&history), Some(rect(0, 0, 26, 22)));

    // Clearing an edge shrinks it back.
    let buffer = trim_buffer(&[(5, 4), (9, 12)]);
    let previous = Some((grown, grown_history, wider));
    let (_, _, shrunk) =
        read_trimmed(&buffer, shape, full, Some(rect(28, 20, 4, 8)), previous).unwrap();
    assert_eq!(shrunk, bounds);

    // Nothing drawn keeps one transparent pixel.
    let (empty, _, bounds) = read_trimmed(&trim_buffer(&[]), shape, full, None, None).unwrap();
    assert_eq!((&*empty, bounds), (&[0u32][..], rect(0, 0, 1, 1)));
}

/// A buffer drawn on the GPU or freed after upload leaves no pixels behind:
/// the next shared-memory commit is read whole and advances history.
#[test]
fn read_whole_handles_dmabuf_and_freed_pixels() {
    let full = rect(0, 0, 40, 30);
    let shape = (40, (0, 0));
    let (pixels, history, spare) = read_whole(None, shape, full, None, None, None, None).unwrap();
    assert!(pixels.is_empty());
    let buffer = trim_buffer(&[(0, 0), (39, 29)]);
    let previous = Some((pixels, history));
    let damage = Some(rect(5, 5, 2, 2));
    let (pixels, ..) =
        read_whole(Some(&buffer), shape, full, damage, None, previous, spare).unwrap();
    assert_eq!(pixels.len(), 40 * 30);
    assert_eq!((pixels[0], pixels[1], pixels[40 * 30 - 1]), (1, 0, 1200));

    let first = trim_buffer(&[(1, 1)]);
    let (_, history, _) = read_whole(Some(&first), shape, full, None, None, None, None).unwrap();
    let freed: Arc<[u32]> = Arc::from([]);
    let second = trim_buffer(&[(2, 2)]);
    let (pixels, next, _) = read_whole(
        Some(&second),
        shape,
        full,
        Some(full),
        None,
        Some((freed, history.clone())),
        None,
    )
    .unwrap();
    assert_eq!(pixels.len(), 40 * 30);
    assert!(next.commit > history.commit);
    assert_eq!(next.since(&history), Some(full));
}

#[test]
fn shm_buffer_width_cannot_wrap_past_the_stride_check() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let thread = std::thread::spawn(move || {
        serve_client(
            server_stream,
            9,
            false,
            ClientShared {
                bell: Arc::default(),
                surfaces: Arc::default(),
                presentation: Arc::default(),
                keymap: Arc::default(),
                output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                input: Arc::default(),
                clipboard: Arc::default(),
                theme: Arc::default(),
                gpu: GpuShared::default(),
                a11y: Arc::default(),
                sandbox: Arc::default(),
                pending_clients: Arc::default(),
            },
        )
    });
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    client
        .send(
            2,
            0,
            Arguments::new().uint(2).string("wl_shm").uint(1).new_id(3),
        )
        .unwrap();
    let file = memfd().unwrap();
    file.set_len(64).unwrap();
    client
        .send_fd(3, 0, Arguments::new().new_id(4).int(64), file.as_fd())
        .unwrap();
    // width * 4 wraps to 0 in 32 bits, so a 4-byte stride once passed.
    client
        .send(
            4,
            0,
            Arguments::new()
                .new_id(5)
                .int(0)
                .int(0x4000_0000)
                .int(1)
                .int(4)
                .uint(1),
        )
        .unwrap();
    let error = thread.join().unwrap().unwrap_err();
    assert!(error.to_string().contains("SHM buffer geometry"), "{error}");
}

#[test]
fn shm_client_commits_owned_surface_copy() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = Arc::new(Mutex::new(SurfaceList::default()));
    let server_shared = Arc::clone(&shared);
    let presentation = Arc::new(AtomicU64::new(0));
    let server_presentation = Arc::clone(&presentation);
    let mut keymap_file = memfd().unwrap();
    let keymap_bytes = b"xkb_keymap {}\0";
    keymap_file.write_all(keymap_bytes).unwrap();
    keymap_file.seek(SeekFrom::Start(0)).unwrap();
    let keymap = Arc::new(Mutex::new(Some(Keymap {
        format: 1,
        file: keymap_file,
        size: keymap_bytes.len() as u32,
        repeat: DEFAULT_REPEAT,
        generation: 1,
    })));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    // Floating: a maximized window fills the screen (a tile would not).
    let input = Arc::new(Mutex::new(floating_hub()));
    let test_input = Arc::clone(&input);
    let thread = std::thread::spawn(move || {
        serve_client(
            server_stream,
            7,
            false,
            ClientShared {
                bell: Arc::default(),
                surfaces: server_shared,
                presentation: server_presentation,
                keymap,
                physical_output_size: Arc::clone(&output_size),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                output_size,
                input,
                clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                theme: Arc::default(),
                gpu: GpuShared::default(),
                a11y: Arc::default(),
                sandbox: Arc::default(),
                pending_clients: Arc::default(),
            },
        )
    });
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    for _ in 0..PUBLIC_GLOBALS {
        assert_eq!(client.receive().unwrap().sender_id, 2);
    }
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(1)
                .string("wl_compositor")
                .uint(4)
                .new_id(3),
        )
        .unwrap();
    client.send(3, 0, Arguments::new().new_id(4)).unwrap();
    client.send(3, 1, Arguments::new().new_id(15)).unwrap();
    client
        .send(15, 1, Arguments::new().int(0).int(0).int(2).int(2))
        .unwrap();
    client.send(4, 5, Arguments::new().object(15)).unwrap();
    client.send(15, 0, Arguments::new()).unwrap();
    client
        .send(
            2,
            0,
            Arguments::new().uint(2).string("wl_shm").uint(1).new_id(5),
        )
        .unwrap();
    let mut file = memfd().unwrap();
    file.set_len(16).unwrap();
    file.write_all(&[
        0x33, 0x22, 0x11, 0xff, 0x66, 0x55, 0x44, 0xff, 0x99, 0x88, 0x77, 0xff, 0xcc, 0xbb, 0xaa,
        0xff,
    ])
    .unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    // Created too small and then grown, as Chromium and GTK do.
    client
        .send_fd(5, 0, Arguments::new().new_id(6).int(8), file.as_fd())
        .unwrap();
    client.send(6, 2, Arguments::new().int(16)).unwrap();
    client
        .send(
            6,
            0,
            Arguments::new()
                .new_id(7)
                .int(0)
                .int(2)
                .int(2)
                .int(8)
                .uint(1),
        )
        .unwrap();
    client
        .send(4, 1, Arguments::new().object(7).int(0).int(0))
        .unwrap();
    client.send(4, 6, Arguments::new()).unwrap();
    for _ in 0..50 {
        if !shared.locked().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let surfaces = shared.locked();
    assert_eq!(surfaces.len(), 1);
    assert_eq!(
        &*surfaces[0].pixels,
        &[0xff112233, 0xff445566, 0xff778899, 0xffaabbcc]
    );
    drop(surfaces);
    // wl_region#15 was destroyed -> wl_display.delete_id(15), then wl_shm
    // announces its two formats, then the buffer is released.
    let del_region = client.receive().unwrap();
    assert_eq!((del_region.sender_id, del_region.opcode), (1, 1));
    assert_eq!(Reader::new(&del_region.body).uint().unwrap(), 15);
    for format in [0, 1] {
        let event = client.receive().unwrap();
        assert_eq!((event.sender_id, event.opcode), (5, 0));
        assert_eq!(Reader::new(&event.body).uint().unwrap(), format);
    }
    assert_eq!(client.receive().unwrap().sender_id, 7);
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(3)
                .string("xdg_wm_base")
                .uint(6)
                .new_id(8),
        )
        .unwrap();
    client.send(3, 0, Arguments::new().new_id(9)).unwrap();
    client
        .send(8, 2, Arguments::new().new_id(10).object(9))
        .unwrap();
    client.send(10, 1, Arguments::new().new_id(11)).unwrap();
    client
        .send(11, 2, Arguments::new().string("Test Window"))
        .unwrap();
    // A version 5+ toplevel learns the window-manager capabilities at
    // once. The first configure answers the initial (bufferless) commit,
    // after the bounds a version 4+ toplevel gets.
    let capabilities = client.receive().unwrap();
    assert_eq!((capabilities.sender_id, capabilities.opcode), (11, 3));
    client.send(9, 6, Arguments::new()).unwrap();
    let bounds = client.receive().unwrap();
    assert_eq!((bounds.sender_id, bounds.opcode), (11, 2));
    assert_eq!(client.receive().unwrap().sender_id, 11);
    let configure = client.receive().unwrap();
    assert_eq!(configure.sender_id, 10);
    let mut configure_reader = Reader::new(&configure.body);
    let serial = configure_reader.uint().unwrap();
    client.send(10, 4, Arguments::new().uint(serial)).unwrap();
    client.send(11, 9, Arguments::new()).unwrap();
    assert_eq!(client.receive().unwrap().opcode, 2);
    let maximized = client.receive().unwrap();
    assert_eq!(maximized.sender_id, 11);
    let mut maximized_reader = Reader::new(&maximized.body);
    assert_eq!(maximized_reader.int().unwrap(), 800);
    // The whole output height (no shell reservations here): without a
    // decoration object the client draws its own title bar.
    assert_eq!(maximized_reader.int().unwrap(), 600);
    let maximized_configure = client.receive().unwrap();
    let mut maximized_serial = Reader::new(&maximized_configure.body);
    client
        .send(
            10,
            4,
            Arguments::new().uint(maximized_serial.uint().unwrap()),
        )
        .unwrap();
    client
        .send(9, 1, Arguments::new().object(7).int(0).int(0))
        .unwrap();
    client.send(9, 6, Arguments::new()).unwrap();
    for _ in 0..50 {
        if shared.locked().len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let surfaces = shared.locked();
    assert_eq!(surfaces.len(), 2);
    assert_eq!(surfaces[1].title, "Test Window");
    drop(surfaces);
    client.send(11, 13, Arguments::new()).unwrap();
    for _ in 0..50 {
        if shared.locked()[1].minimized {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(shared.locked()[1].minimized);
    // The buffer is released, and the minimized window is told it is
    // suspended (bounds, configure with state 9, xdg_surface serial).
    let mut released = false;
    let mut suspended = false;
    let mut serial = false;
    while !(released && suspended && serial) {
        let event = client.receive().unwrap();
        match (event.sender_id, event.opcode) {
            (7, 0) => released = true,
            (11, 2) => {}
            (11, 0) => {
                let mut reader = Reader::new(&event.body);
                reader.int().unwrap();
                reader.int().unwrap();
                let states = reader.array().unwrap();
                suspended = states.chunks(4).any(|state| state == 9u32.to_ne_bytes());
            }
            (10, 0) => serial = true,
            other => panic!("unexpected event {other:?}"),
        }
    }
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(4)
                .string("wl_seat")
                .uint(7)
                .new_id(12),
        )
        .unwrap();
    assert_eq!(client.receive().unwrap().sender_id, 12);
    assert_eq!(client.receive().unwrap().sender_id, 12);
    client.send(12, 0, Arguments::new().new_id(13)).unwrap();
    client.send(12, 1, Arguments::new().new_id(14)).unwrap();
    client.register_fd_event(14, 0, 1);
    let keymap_event = client.receive().unwrap();
    assert_eq!(keymap_event.sender_id, 14);
    assert_eq!(keymap_event.fds.len(), 1);
    assert_eq!(client.receive().unwrap().sender_id, 14);
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(5)
                .string("wl_output")
                .uint(4)
                .new_id(15),
        )
        .unwrap();
    for _ in 0..6 {
        assert_eq!(client.receive().unwrap().sender_id, 15);
    }
    // The surfaces already shown enter the new output.
    for surface in [4, 9] {
        let entered = client.receive().unwrap();
        assert_eq!((entered.sender_id, entered.opcode), (surface, 0));
        assert_eq!(Reader::new(&entered.body).uint().unwrap(), 15);
    }
    {
        let mut hub = test_input.locked();
        queue_input(
            &mut hub,
            7,
            RoutedInput::PointerEnter {
                surface: 9,
                x: 3.0,
                y: 4.0,
            },
        );
        queue_input(&mut hub, 7, RoutedInput::KeyboardEnter { surface: 9 });
        queue_input(
            &mut hub,
            7,
            RoutedInput::Key {
                key: 30,
                pressed: true,
            },
        );
    }
    client
        .send(9, 2, Arguments::new().int(0).int(0).int(1).int(1))
        .unwrap();
    // wl_pointer.enter, then the frame a version 5+ seat requires.
    let enter = client.receive().unwrap();
    assert_eq!((enter.sender_id, enter.opcode), (13, 0));
    let frame = client.receive().unwrap();
    assert_eq!((frame.sender_id, frame.opcode), (13, 5));
    assert_eq!(client.receive().unwrap().sender_id, 14);
    assert_eq!(client.receive().unwrap().sender_id, 14);
    client.send(9, 3, Arguments::new().new_id(16)).unwrap();
    client.send(9, 6, Arguments::new()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(12));
    presentation.store(1, Ordering::Release);
    client
        .send(9, 2, Arguments::new().int(0).int(0).int(1).int(1))
        .unwrap();
    assert_eq!(client.receive().unwrap().sender_id, 16);
    assert_eq!(client.receive().unwrap().sender_id, 1);
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(GLOBAL_DECORATION_MANAGER)
                .string("zxdg_decoration_manager_v1")
                .uint(1)
                .new_id(17),
        )
        .unwrap();
    client
        .send(17, 1, Arguments::new().new_id(18).object(11))
        .unwrap();
    let decoration = client.receive().unwrap();
    assert_eq!(decoration.sender_id, 18);
    assert_eq!(Reader::new(&decoration.body).uint().unwrap(), 2);
    // A decoration configure is always followed by an xdg_surface one.
    let configure = client.receive().unwrap();
    assert_eq!((configure.sender_id, configure.opcode), (10, 0));
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(GLOBAL_VIEWPORTER)
                .string("wp_viewporter")
                .uint(1)
                .new_id(19),
        )
        .unwrap();
    client
        .send(19, 1, Arguments::new().new_id(20).object(9))
        .unwrap();
    client
        .send(20, 2, Arguments::new().int(320).int(240))
        .unwrap();
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(GLOBAL_SUBCOMPOSITOR)
                .string("wl_subcompositor")
                .uint(1)
                .new_id(21),
        )
        .unwrap();
    client.send(3, 0, Arguments::new().new_id(22)).unwrap();
    client
        .send(21, 1, Arguments::new().new_id(23).object(22).object(9))
        .unwrap();
    client
        .send(23, 1, Arguments::new().int(12).int(18))
        .unwrap();
    client.send(23, 0, Arguments::new()).unwrap();
    let del_sub = client.receive().unwrap();
    assert_eq!((del_sub.sender_id, del_sub.opcode), (1, 1));
    assert_eq!(Reader::new(&del_sub.body).uint().unwrap(), 23);
    client.send(8, 1, Arguments::new().new_id(24)).unwrap();
    client
        .send(24, 1, Arguments::new().int(20).int(10))
        .unwrap();
    client
        .send(24, 2, Arguments::new().int(5).int(6).int(40).int(20))
        .unwrap();
    client.send(3, 0, Arguments::new().new_id(25)).unwrap();
    client
        .send(8, 2, Arguments::new().new_id(26).object(25))
        .unwrap();
    client
        .send(26, 2, Arguments::new().new_id(27).object(10).object(24))
        .unwrap();
    let popup_configure = client.receive().unwrap();
    assert_eq!(popup_configure.sender_id, 27);
    let mut popup_reader = Reader::new(&popup_configure.body);
    assert_eq!(
        (
            popup_reader.int().unwrap(),
            popup_reader.int().unwrap(),
            popup_reader.int().unwrap(),
            popup_reader.int().unwrap()
        ),
        // No anchor or gravity: centred on the anchor rectangle.
        (15, 11, 20, 10)
    );
    let popup_surface_configure = client.receive().unwrap();
    assert_eq!(popup_surface_configure.sender_id, 26);
    let popup_serial = Reader::new(&popup_surface_configure.body).uint().unwrap();
    client
        .send(26, 4, Arguments::new().uint(popup_serial))
        .unwrap();
    client
        .send(25, 1, Arguments::new().object(7).int(0).int(0))
        .unwrap();
    client.send(25, 6, Arguments::new()).unwrap();
    for _ in 0..50 {
        if shared.locked().len() == 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let popup_surfaces = shared.locked();
    assert_eq!(popup_surfaces[2].kind, SurfaceKind::Popup);
    assert_eq!(
        (popup_surfaces[2].x, popup_surfaces[2].y),
        (popup_surfaces[1].x + 15, popup_surfaces[1].y + 11)
    );
    drop(popup_surfaces);
    drop(client);
    let _ = thread.join();
}

#[test]
fn a_window_dragged_onto_the_taskbar_keeps_its_title_bar_reachable() {
    let mut window = drag_window(1, 2, 48);
    window.y = 60;
    (window.width, window.height) = (300, 120);
    window.buffer_size = (300, 120);
    window.pixels = vec![0; 36_000].into();
    window.floating = true;
    window.client_decorated = false;
    let server = drag_server(vec![window]);
    server.input.locked().reserved_bottom = 48;
    server.set_layout_mode(LayoutMode::Floating);
    let work_bottom = 600 - 48;
    // Grab the title bar and drop it deep into the taskbar.
    server.forward_input(InputEvent::PointerMotion { x: 80.0, y: 45.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 80.0, y: 590.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    let frame = server.input.locked().wm.window((1, 2)).unwrap().float_frame;
    assert!(
        frame.y + 40 <= work_bottom,
        "title bar under the taskbar: {frame:?}"
    );
    assert!(frame.y > 400, "the drag did not move the window: {frame:?}");
    let content_y = server.surfaces()[0].y;
    assert!(content_y > frame.y && content_y < work_bottom);
    // The title bar can be grabbed again and the window brought back.
    server.forward_input(InputEvent::PointerMotion {
        x: 80.0,
        y: f64::from(frame.y + 15),
    });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 80.0, y: 300.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    let back = server.input.locked().wm.window((1, 2)).unwrap().float_frame;
    assert_eq!(back.y, 300 - 15);
}

#[test]
fn floating_move_and_workspace_switch_are_deterministic() {
    let window = SurfaceSnapshot {
        client_id: 1,
        surface_id: 2,
        width: 300,
        height: 120,
        buffer_size: (300, 120),
        pixels: vec![0; 36_000].into(),
        title: "Move".into(),
        app_id: "test.move".into(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: true,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 48,
        y: 60,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    };
    let server = InnerServer {
        bell: Arc::default(),
        stop_waker: Arc::new(Waker::new().unwrap()),
        path: PathBuf::from("/tmp/crystal-inner-nonexistent-test-socket"),
        display_name: "test".into(),
        surfaces: Arc::new(Mutex::new(SurfaceList::from(vec![window]))),
        stop: Arc::new(AtomicBool::new(false)),
        thread: None,
        presentation: Arc::new(AtomicU64::new(0)),
        keymap: Arc::new(Mutex::new(None)),
        repeat: Mutex::new(DEFAULT_REPEAT),
        output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::new(Mutex::new(InputHub::default())),
        clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
        theme: Arc::default(),
        protocol_errors: Arc::new(AtomicU64::new(0)),
        gpu: GpuShared::default(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
        atspi_bus: Mutex::new(None),
    };
    server.set_layout_mode(LayoutMode::Floating);
    server.forward_input(InputEvent::PointerMotion { x: 100.0, y: 35.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 150.0, y: 115.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    let moved = server.surfaces();
    assert_eq!((moved[0].x, moved[0].y), (98, 140));
    server.forward_input(InputEvent::PointerMotion { x: 280.0, y: 120.0 });
    assert_eq!(
        server.surfaces()[0].decoration_hover,
        Some(DecorationControl::Minimize)
    );
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    assert!(server.surfaces.locked()[0].minimized);
    server.surfaces.locked()[0].minimized = false;
    server.forward_input(InputEvent::PointerMotion { x: 330.0, y: 120.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    assert!(
        server
            .input
            .locked()
            .queues
            .get(&1)
            .is_some_and(|events| events.iter().any(|event| matches!(
                event,
                RoutedInput::WindowState {
                    surface: 2,
                    maximized: Some(true),
                    fullscreen: None
                }
            )))
    );
    server.surfaces.locked()[0].maximized = false;
    if let Some(w) = server.input.locked().wm.window_mut((1, 2)) {
        w.maximized = false;
        if let Some(restored) = w.restore_frame.take() {
            w.float_frame = restored;
            w.target_frame = restored;
        }
    }
    server.forward_input(InputEvent::PointerMotion { x: 397.0, y: 259.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 447.0, y: 289.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    assert!(
        server
            .input
            .locked()
            .queues
            .get(&1)
            .is_some_and(|events| events.iter().any(|event| matches!(
                event,
                RoutedInput::Configure {
                    surface: 2,
                    width: 350,
                    height: 150
                }
            )))
    );
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 46,
        pressed: true,
    });
    assert!(server.input.locked().queues.get(&1).is_some_and(|events| {
        events
            .iter()
            .any(|event| matches!(event, RoutedInput::Close { surface: 2 }))
    }));
    server.set_animations_enabled(false);
    server.forward_input(InputEvent::Key {
        key: 3,
        pressed: true,
    });
    assert!(server.surfaces().is_empty());
    // Super+R opens Start with search; the shell owns its state.
    server.forward_input(InputEvent::Key {
        key: 19,
        pressed: true,
    });
    assert_eq!(
        server.input.locked().active_panel,
        Some(protocol::PANEL_START_SEARCH)
    );
    assert_eq!(
        server.take_panel_request(),
        Some(protocol::PANEL_START_SEARCH)
    );
    // Super+R again closes it.
    server.forward_input(InputEvent::Key {
        key: 19,
        pressed: true,
    });
    assert_eq!(server.input.locked().active_panel, None);
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));
    // Super+Q is free; Super+T opens the terminal.
    server.forward_input(InputEvent::Key {
        key: 16,
        pressed: true,
    });
    assert!(!server.take_terminal_request());
    server.forward_input(InputEvent::Key {
        key: 20,
        pressed: true,
    });
    assert!(server.take_terminal_request());
    assert!(!server.take_terminal_request());
    server.forward_input(InputEvent::Key {
        key: 18,
        pressed: true,
    });
    assert!(server.take_files_request());
    assert!(!server.take_files_request());
    server.forward_input(InputEvent::Key {
        key: 48,
        pressed: true,
    });
    assert!(server.take_browser_request());
    assert!(!server.take_browser_request());
    assert_eq!(server.input.locked().active_panel, None);
    server.surfaces.locked().push(SurfaceSnapshot {
        client_id: u64::MAX,
        surface_id: 99,
        width: 800,
        height: 552,
        buffer_size: (800, 552),
        pixels: vec![0; 800 * 552].into(),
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
        x: 0,
        y: 0,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Desktop,
        argb: true,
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
    });
    server.forward_input(InputEvent::PointerMotion { x: 10.0, y: 10.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    assert!(
        server
            .input
            .locked()
            .queues
            .get(&u64::MAX)
            .is_some_and(|events| events.iter().any(|event| matches!(
                event,
                RoutedInput::PointerButton {
                    button: 0x110,
                    pressed: true
                }
            )))
    );
}

#[test]
fn border_resize_paces_configures_and_keeps_the_far_edge() {
    let window = SurfaceSnapshot {
        client_id: 1,
        surface_id: 2,
        width: 300,
        height: 200,
        buffer_size: (300, 200),
        pixels: vec![0; 60_000].into(),
        title: "Resize".into(),
        app_id: "test.resize".into(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: true,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 100,
        y: 100,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    };
    let server = InnerServer {
        bell: Arc::default(),
        stop_waker: Arc::new(Waker::new().unwrap()),
        path: PathBuf::from("/tmp/crystal-inner-nonexistent-resize-socket"),
        display_name: "test".into(),
        surfaces: Arc::new(Mutex::new(SurfaceList::from(vec![window]))),
        stop: Arc::new(AtomicBool::new(false)),
        thread: None,
        presentation: Arc::new(AtomicU64::new(0)),
        keymap: Arc::new(Mutex::new(None)),
        repeat: Mutex::new(DEFAULT_REPEAT),
        output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::new(Mutex::new(InputHub::default())),
        clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
        theme: Arc::default(),
        protocol_errors: Arc::new(AtomicU64::new(0)),
        gpu: GpuShared::default(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
        atspi_bus: Mutex::new(None),
    };
    server.set_layout_mode(LayoutMode::Floating);
    let configures = || {
        server
            .input
            .locked()
            .queues
            .get(&1)
            .map(|events| {
                events
                    .iter()
                    .filter_map(|event| match event {
                        RoutedInput::Configure { width, height, .. } => Some((*width, *height)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    // The body shows the arrow; the invisible border outside the
    // frame's left edge shows the horizontal resize arrow.
    server.forward_input(InputEvent::PointerMotion { x: 250.0, y: 200.0 });
    assert_eq!(server.cursor_shape(), CursorShape::Arrow);
    server.forward_input(InputEvent::PointerMotion { x: 94.0, y: 200.0 });
    assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);
    server.input.locked().queues.clear();
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 64.0, y: 200.0 });
    server.forward_input(InputEvent::PointerMotion { x: 54.0, y: 200.0 });
    server.forward_input(InputEvent::PointerMotion { x: 44.0, y: 200.0 });
    // One configure in flight; the window waits for the client.
    assert_eq!(configures(), [(330, 200)]);
    assert_eq!(server.surfaces()[0].x, 100);
    assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);
    // The client commits at the new size: the right edge stays at 400
    // and the latest size goes out.
    let mut position = (100, 100);
    {
        let mut hub = server.input.locked();
        settle_resize(&mut hub, (1, 2), (330, 200), true, &mut position);
    }
    assert_eq!(position, (70, 100));
    assert_eq!(configures(), [(330, 200), (350, 200)]);
    // A commit that does not answer the latest configure sends nothing.
    {
        let mut hub = server.input.locked();
        settle_resize(&mut hub, (1, 2), (330, 200), false, &mut position);
    }
    assert_eq!(configures().len(), 2);
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    // Releasing sends the final size, without the resizing state, and
    // the anchor holds until the client commits it.
    assert_eq!(configures(), [(330, 200), (350, 200), (350, 200)]);
    let mut position = (70, 100);
    {
        let mut hub = server.input.locked();
        settle_resize(&mut hub, (1, 2), (350, 200), true, &mut position);
        assert!(hub.resize_anchor.is_none());
    }
    assert_eq!(position, (50, 100));
    // Releasing on the border keeps the resize arrow without a motion.
    server.forward_input(InputEvent::PointerMotion { x: 94.0, y: 200.0 });
    for pressed in [true, false] {
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed,
        });
    }
    assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);
}

/// The shell's state sync leaves the WM alone until the surface list, the
/// WM, or the keyboard focus changes.
#[test]
fn the_wm_sync_runs_only_after_a_change() {
    let surface = |id: u32, x: i32| SurfaceSnapshot {
        client_id: 1,
        surface_id: id,
        width: 200,
        height: 150,
        buffer_size: (200, 150),
        pixels: Vec::new().into(),
        title: String::new(),
        app_id: String::new(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: true,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x,
        y: 100,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    };
    let mut surfaces = SurfaceList::from(vec![surface(2, 100)]);
    let mut hub = InputHub::default();
    sync_surfaces_into_wm_if_changed(&mut hub, &surfaces);
    assert!(hub.wm.contains((1, 2)));
    let synced = hub.wm.generation();
    sync_surfaces_into_wm_if_changed(&mut hub, &surfaces);
    assert_eq!(hub.wm.generation(), synced, "nothing changed");
    surfaces.push(surface(3, 305));
    sync_surfaces_into_wm_if_changed(&mut hub, &surfaces);
    assert!(hub.wm.contains((1, 3)));
    surfaces[0].minimized = true;
    sync_surfaces_into_wm_if_changed(&mut hub, &surfaces);
    assert!(hub.wm.window((1, 2)).unwrap().minimized);
    // A WM change made elsewhere is synced over again.
    hub.wm.window_mut((1, 2)).unwrap().minimized = false;
    sync_surfaces_into_wm_if_changed(&mut hub, &surfaces);
    assert!(hub.wm.window((1, 2)).unwrap().minimized);
}

#[test]
fn resize_border_is_covered_by_windows_above() {
    let surface = |id: u32, x: i32| SurfaceSnapshot {
        client_id: 1,
        surface_id: id,
        width: 200,
        height: 150,
        buffer_size: (200, 150),
        pixels: Vec::new().into(),
        title: String::new(),
        app_id: String::new(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: true,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x,
        y: 100,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    };
    // Window 3 is stacked above window 2 and covers its right border.
    let surfaces = vec![surface(2, 100), surface(3, 305)];
    let mut hub = InputHub::default();
    sync_surfaces_into_wm(&mut hub, &surfaces);
    hub.wm
        .set_layout_mode(LayoutMode::Floating, (800, 600), (0, 0), Instant::now());
    let hit = |x: f64, y: f64| resize_hit(&surfaces, &hub.wm, 0, x, y);
    assert_eq!(hit(95.0, 150.0).map(|(id, _)| id), Some((1, 2)));
    // Inside window 3's left border, which is above window 2.
    assert_eq!(hit(306.0, 150.0).map(|(id, _)| id), Some((1, 3)));
    // Window 3's body covers window 2's right border.
    assert_eq!(hit(320.0, 150.0), None);
}

#[test]
fn clipboard_forwards_transfer_fd_without_copying_payload() {
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let keymap = Arc::new(Mutex::new(None));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    // Only the focused client (or one under it) may set the clipboard.
    let input = Arc::new(Mutex::new(InputHub {
        keyboard_focus: Some((41, 1)),
        ..InputHub::default()
    }));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let spawn_client = |client_id| {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let state = ClientShared {
            bell: Arc::clone(&bell),
            surfaces: Arc::clone(&surfaces),
            presentation: Arc::clone(&presentation),
            keymap: Arc::clone(&keymap),
            output_size: Arc::clone(&output_size),
            physical_output_size: Arc::clone(&output_size),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::clone(&input),
            clipboard: Arc::clone(&clipboard),
            theme: Arc::clone(&theme),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
            sandbox: Arc::default(),
            pending_clients: Arc::default(),
        };
        let thread =
            std::thread::spawn(move || serve_client(server_stream, client_id, false, state));
        (Connection::from_stream(client_stream).unwrap(), thread)
    };
    let (mut source, source_thread) = spawn_client(41);
    let (mut receiver, receiver_thread) = spawn_client(42);

    fn bind_clipboard_client(client: &mut Connection) {
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        for _ in 0..PUBLIC_GLOBALS {
            assert_eq!(client.receive().unwrap().sender_id, 2);
        }
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_SEAT)
                    .string("wl_seat")
                    .uint(7)
                    .new_id(3),
            )
            .unwrap();
        assert_eq!(client.receive().unwrap().sender_id, 3);
        assert_eq!(client.receive().unwrap().sender_id, 3);
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_DATA_DEVICE_MANAGER)
                    .string("wl_data_device_manager")
                    .uint(3)
                    .new_id(4),
            )
            .unwrap();
        client
            .send(4, 1, Arguments::new().new_id(5).object(3))
            .unwrap();
    }

    bind_clipboard_client(&mut source);
    bind_clipboard_client(&mut receiver);
    // Each client has its own server thread: a round trip makes sure the
    // receiver's data device exists before the selection is set, or the
    // selection may be broadcast before it and never reach it.
    receiver.send(1, 0, Arguments::new().new_id(7)).unwrap();
    while receiver.receive().unwrap().sender_id != 7 {}
    source.send(4, 0, Arguments::new().new_id(6)).unwrap();
    source
        .send(6, 0, Arguments::new().string("text/plain;charset=utf-8"))
        .unwrap();
    source
        .send(5, 1, Arguments::new().object(6).uint(1))
        .unwrap();

    let mut receiver_offer = None;
    for _ in 0..6 {
        let event = receiver.receive().unwrap();
        if (event.sender_id, event.opcode) == (5, 0) {
            receiver_offer = Some(Reader::new(&event.body).uint().unwrap());
        }
        if event.sender_id == 5 && event.opcode == 5 && receiver_offer.is_some() {
            break;
        }
    }
    let receiver_offer = receiver_offer.expect("selection must create a data offer");
    let mut transfer = memfd().unwrap();
    transfer.set_len(64).unwrap();
    receiver
        .send_fd(
            receiver_offer,
            1,
            Arguments::new().string("text/plain;charset=utf-8"),
            transfer.as_fd(),
        )
        .unwrap();
    source.register_fd_event(6, 1, 1);
    let sent = loop {
        let event = source.receive().unwrap();
        if (event.sender_id, event.opcode) == (6, 1) {
            break event;
        }
    };
    assert_eq!(sent.fds.len(), 1);
    let mut destination = File::from(sent.fds.into_iter().next().unwrap());
    destination.write_all(b"crystal clipboard").unwrap();
    transfer.seek(SeekFrom::Start(0)).unwrap();
    let mut payload = [0u8; 17];
    std::io::Read::read_exact(&mut transfer, &mut payload).unwrap();
    assert_eq!(&payload, b"crystal clipboard");

    drop(source);
    drop(receiver);
    let _ = source_thread.join();
    let _ = receiver_thread.join();
}

#[test]
fn malformed_client_isolated_from_following_valid_client() {
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let keymap = Arc::new(Mutex::new(None));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let input = Arc::new(Mutex::new(InputHub::default()));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let spawn_client = |client_id| {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = ClientShared {
            bell: Arc::clone(&bell),
            surfaces: Arc::clone(&surfaces),
            presentation: Arc::clone(&presentation),
            keymap: Arc::clone(&keymap),
            output_size: Arc::clone(&output_size),
            physical_output_size: Arc::clone(&output_size),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::clone(&input),
            clipboard: Arc::clone(&clipboard),
            theme: Arc::clone(&theme),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
            sandbox: Arc::default(),
            pending_clients: Arc::default(),
        };
        let thread =
            std::thread::spawn(move || serve_client(server_stream, client_id, false, shared));
        (Connection::from_stream(client_stream).unwrap(), thread)
    };

    let (mut malformed, malformed_thread) = spawn_client(70);
    malformed
        .send(999, 0, Arguments::new().uint(0xdead_beef))
        .unwrap();
    let malformed_result = malformed_thread.join().unwrap();
    assert!(malformed_result.is_err());
    drop(malformed);

    let (mut valid, valid_thread) = spawn_client(71);
    valid.send(1, 0, Arguments::new().new_id(2)).unwrap();
    let done = valid.receive().unwrap();
    assert_eq!((done.sender_id, done.opcode), (2, 0));
    let deleted = valid.receive().unwrap();
    assert_eq!((deleted.sender_id, deleted.opcode), (1, 1));
    assert_eq!(Reader::new(&deleted.body).uint().unwrap(), 2);
    drop(valid);
    assert!(
        valid_thread
            .join()
            .unwrap()
            .is_err_and(|error| peer_shutdown(&error))
    );
    assert!(surfaces.locked().is_empty());
}

#[test]
fn drag_and_drop_negotiates_and_finishes_across_clients() {
    let surfaces = Arc::new(Mutex::new(SurfaceList::from(vec![
        SurfaceSnapshot {
            client_id: 81,
            surface_id: 7,
            width: 100,
            height: 100,
            buffer_size: (100, 100),
            pixels: vec![0; 10_000].into(),
            title: "source".into(),
            app_id: "test.source".into(),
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
            kind: SurfaceKind::Application,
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
        },
        SurfaceSnapshot {
            client_id: 82,
            surface_id: 7,
            width: 100,
            height: 100,
            buffer_size: (100, 100),
            pixels: vec![0; 10_000].into(),
            title: "target".into(),
            app_id: "test.target".into(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 200,
            y: 0,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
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
        },
    ])));
    let presentation = Arc::new(AtomicU64::new(0));
    let keymap = Arc::new(Mutex::new(None));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let input = Arc::new(Mutex::new(InputHub {
        pointer_focus: Some((81, 7)),
        pointer_x: 10.0,
        pointer_y: 10.0,
        ..InputHub::default()
    }));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let spawn_client = |client_id| {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = ClientShared {
            bell: Arc::clone(&bell),
            surfaces: Arc::clone(&surfaces),
            presentation: Arc::clone(&presentation),
            keymap: Arc::clone(&keymap),
            output_size: Arc::clone(&output_size),
            physical_output_size: Arc::clone(&output_size),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::clone(&input),
            clipboard: Arc::clone(&clipboard),
            theme: Arc::clone(&theme),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
            sandbox: Arc::default(),
            pending_clients: Arc::default(),
        };
        let thread =
            std::thread::spawn(move || serve_client(server_stream, client_id, false, shared));
        (Connection::from_stream(client_stream).unwrap(), thread)
    };
    fn bind_drag_client(client: &mut Connection) {
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        for _ in 0..PUBLIC_GLOBALS {
            assert_eq!(client.receive().unwrap().sender_id, 2);
        }
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_SEAT)
                    .string("wl_seat")
                    .uint(7)
                    .new_id(3),
            )
            .unwrap();
        assert_eq!(client.receive().unwrap().sender_id, 3);
        assert_eq!(client.receive().unwrap().sender_id, 3);
        client.send(3, 0, Arguments::new().new_id(9)).unwrap();
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_DATA_DEVICE_MANAGER)
                    .string("wl_data_device_manager")
                    .uint(3)
                    .new_id(4),
            )
            .unwrap();
        client
            .send(4, 1, Arguments::new().new_id(5).object(3))
            .unwrap();
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_COMPOSITOR)
                    .string("wl_compositor")
                    .uint(4)
                    .new_id(6),
            )
            .unwrap();
        client.send(6, 0, Arguments::new().new_id(7)).unwrap();
        roundtrip(client, 98);
    }

    let (mut source, source_thread) = spawn_client(81);
    let (mut target, target_thread) = spawn_client(82);
    bind_drag_client(&mut source);
    bind_drag_client(&mut target);
    let server = InnerServer {
        bell: Arc::clone(&bell),
        stop_waker: Arc::new(Waker::new().unwrap()),
        path: PathBuf::from("/tmp/crystal-inner-dnd-test-nonexistent"),
        display_name: "test".into(),
        surfaces: Arc::clone(&surfaces),
        stop: Arc::new(AtomicBool::new(false)),
        thread: None,
        presentation,
        keymap,
        repeat: Mutex::new(DEFAULT_REPEAT),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        output_size,
        input,
        clipboard,
        theme: Arc::clone(&theme),
        protocol_errors: Arc::new(AtomicU64::new(0)),
        gpu: GpuShared::default(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
        atspi_bus: Mutex::new(None),
    };
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    let grab_event = source.receive().unwrap();
    assert_eq!((grab_event.sender_id, grab_event.opcode), (9, 3));
    let mut grab_reader = Reader::new(&grab_event.body);
    let grab_serial = grab_reader.uint().unwrap();
    let _time = grab_reader.uint().unwrap();
    assert_eq!(grab_reader.uint().unwrap(), 0x110);
    assert_eq!(grab_reader.uint().unwrap(), 1);

    source.send(4, 0, Arguments::new().new_id(8)).unwrap();
    source
        .send(8, 0, Arguments::new().string("text/uri-list"))
        .unwrap();
    source.send(8, 2, Arguments::new().uint(3)).unwrap();
    source
        .send(
            5,
            0,
            Arguments::new()
                .object(8)
                .object(7)
                .object(0)
                .uint(grab_serial),
        )
        .unwrap();
    for _ in 0..50 {
        if server.clipboard.locked().drag.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    server.forward_input(InputEvent::PointerMotion { x: 220.0, y: 30.0 });
    let introduced = target.receive().unwrap();
    assert_eq!((introduced.sender_id, introduced.opcode), (5, 0));
    let offer = Reader::new(&introduced.body).uint().unwrap();
    let mime = target.receive().unwrap();
    assert_eq!((mime.sender_id, mime.opcode), (offer, 0));
    assert_eq!(Reader::new(&mime.body).string().unwrap(), "text/uri-list");
    let actions = target.receive().unwrap();
    assert_eq!((actions.sender_id, actions.opcode), (offer, 1));
    assert_eq!(Reader::new(&actions.body).uint().unwrap(), 3);
    let enter = target.receive().unwrap();
    assert_eq!((enter.sender_id, enter.opcode), (5, 1));
    let mut enter_reader = Reader::new(&enter.body);
    let _serial = enter_reader.uint().unwrap();
    assert_eq!(enter_reader.uint().unwrap(), 7);
    assert_eq!(enter_reader.int().unwrap(), to_fixed(20.0));
    assert_eq!(enter_reader.int().unwrap(), to_fixed(30.0));
    assert_eq!(enter_reader.uint().unwrap(), offer);

    server.forward_input(InputEvent::PointerMotion { x: 225.0, y: 35.0 });
    let motion = target.receive().unwrap();
    assert_eq!((motion.sender_id, motion.opcode), (5, 3));
    let mut motion_reader = Reader::new(&motion.body);
    let _time = motion_reader.uint().unwrap();
    assert_eq!(motion_reader.int().unwrap(), to_fixed(25.0));
    assert_eq!(motion_reader.int().unwrap(), to_fixed(35.0));

    target
        .send(offer, 0, Arguments::new().uint(55).string("text/uri-list"))
        .unwrap();
    target
        .send(offer, 4, Arguments::new().uint(3).uint(1))
        .unwrap();
    let selected_action = target.receive().unwrap();
    assert_eq!(
        (selected_action.sender_id, selected_action.opcode),
        (offer, 2)
    );
    assert_eq!(Reader::new(&selected_action.body).uint().unwrap(), 1);
    let target_event = loop {
        let event = source.receive().unwrap();
        if (event.sender_id, event.opcode) == (8, 0) {
            break event;
        }
    };
    assert_eq!(
        Reader::new(&target_event.body).string().unwrap(),
        "text/uri-list"
    );
    let source_action = loop {
        let event = source.receive().unwrap();
        if (event.sender_id, event.opcode) == (8, 5) {
            break event;
        }
    };
    assert_eq!((source_action.sender_id, source_action.opcode), (8, 5));

    let mut transfer = memfd().unwrap();
    transfer.set_len(32).unwrap();
    target
        .send_fd(
            offer,
            1,
            Arguments::new().string("text/uri-list"),
            transfer.as_fd(),
        )
        .unwrap();
    source.register_fd_event(8, 1, 1);
    let send = source.receive().unwrap();
    assert_eq!((send.sender_id, send.opcode), (8, 1));
    assert_eq!(send.fds.len(), 1);
    let mut destination = File::from(send.fds.into_iter().next().unwrap());
    destination.write_all(b"file:///tmp/crystal\n").unwrap();
    transfer.seek(SeekFrom::Start(0)).unwrap();
    let mut payload = [0; 20];
    std::io::Read::read_exact(&mut transfer, &mut payload).unwrap();
    assert_eq!(&payload, b"file:///tmp/crystal\n");

    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    let drop_event = target.receive().unwrap();
    assert_eq!((drop_event.sender_id, drop_event.opcode), (5, 4));
    // The drop took the release: the source no longer holds the button.
    assert!(server.input.locked().client_buttons.is_empty());
    let performed = source.receive().unwrap();
    assert_eq!((performed.sender_id, performed.opcode), (8, 3));
    target.send(offer, 3, Arguments::new()).unwrap();
    let finished = source.receive().unwrap();
    assert_eq!((finished.sender_id, finished.opcode), (8, 4));
    for _ in 0..50 {
        if server.clipboard.locked().drag.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(server.clipboard.locked().drag.is_none());

    drop(source);
    drop(target);
    let _ = source_thread.join();
    let _ = target_thread.join();
}

#[test]
fn drag_leave_resets_target_mime_and_action_feedback() {
    let mut clipboard = ClipboardHub {
        drag: Some(DragDescriptor {
            source: Some(SelectionDescriptor {
                client: 91,
                source: 8,
                mime_types: vec!["text/plain".into()],
                actions: 3,
                compositor_text: None,
                compositor_bytes: None,
            }),
            origin_client: 91,
            origin_surface: 7,
            icon_surface: None,
            icon_offset: (0, 0),
            toplevel: None,
            copy: false,
            target: None,
            dropped: false,
        }),
        queues: HashMap::from([91, 92].map(|client| (client, VecDeque::new()))),
        ..ClipboardHub::default()
    };
    route_drag_motion(&mut clipboard, Some((92, 17, 4.0, 6.0)));
    assert!(matches!(
        clipboard.queues.get_mut(&92).unwrap().pop_front(),
        Some(ClipboardEvent::DragEnter { surface: 17, .. })
    ));

    route_drag_motion(&mut clipboard, None);
    assert!(matches!(
        clipboard.queues.get_mut(&92).unwrap().pop_front(),
        Some(ClipboardEvent::DragLeave)
    ));
    let source_events = clipboard.queues.get_mut(&91).unwrap();
    assert!(matches!(
        source_events.pop_front(),
        Some(ClipboardEvent::Target {
            source: 8,
            mime_type: None
        })
    ));
    assert!(matches!(
        source_events.pop_front(),
        Some(ClipboardEvent::Action {
            source: 8,
            action: 0
        })
    ));
    assert_eq!(clipboard.drag.as_ref().unwrap().target, None);
}

#[test]
fn output_resize_reconfigures_bound_output_and_maximized_toplevel() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let mut server_connection = Connection::from_stream(server_stream).unwrap();
    let mut client_connection = Connection::from_stream(client_stream).unwrap();
    let mut objects = HashMap::from([
        (
            3,
            Object::Output {
                version: 4,
                head: 0,
            },
        ),
        (
            6,
            Object::Surface {
                attached: None,
                role: Some(SurfaceRole::Xdg(7)),
                frame_callbacks: Vec::new(),
                glass_regions: Vec::new(),
                glass_dirty: false,
                buffer_scale: 1,
                pending_buffer_scale: 1,
                damage: None,
                surface_damage: None,
                version: 6,
            },
        ),
        (
            7,
            Object::XdgSurface {
                surface: 6,
                wm_base: 3,
                version: 6,
                configure_serial: None,
                acked: true,
                toplevel: Some(8),
                popup: None,
            },
        ),
        (
            8,
            Object::XdgToplevel {
                xdg_surface: 7,
                version: 6,
                title: "Resize".into(),
                app_id: "test.resize".into(),
                maximized: true,
                fullscreen: false,
                parent: None,
                dialog: false,
                modal: false,
                icon: None,
                tag: String::new(),
                min_size: (0, 0),
                max_size: (0, 0),
                foreign_parent: None,
            },
        ),
    ]);
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let input = Arc::new(Mutex::new(floating_hub()));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let mut context = ClientContext {
        client_id: 101,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_key_serial: None,
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        last_output_size: (640u64 << 32) | 480,
        last_physical_output_size: (640u64 << 32) | 480,
        last_output_scale_120: 120,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0000,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        // Crystal draws its frame, so the configure leaves room for it.
        server_decorated: HashSet::from([8]),
    };

    for (width, height) in [(800, 600), (1024, 768), (777, 555)] {
        output_size.store((width << 32) | height, Ordering::Release);
        send_pending_output(&mut server_connection, &mut objects, &mut context).unwrap();
        let geometry = client_connection.receive().unwrap();
        assert_eq!((geometry.sender_id, geometry.opcode), (3, 0));
        let mode = client_connection.receive().unwrap();
        assert_eq!((mode.sender_id, mode.opcode), (3, 1));
        let mut mode_reader = Reader::new(&mode.body);
        assert_eq!(mode_reader.uint().unwrap(), 3);
        assert_eq!(mode_reader.int().unwrap(), width as i32);
        assert_eq!(mode_reader.int().unwrap(), height as i32);
        assert_eq!(mode_reader.int().unwrap(), 60_000);
        assert_eq!(client_connection.receive().unwrap().opcode, 3);
        assert_eq!(client_connection.receive().unwrap().opcode, 4);
        assert_eq!(client_connection.receive().unwrap().opcode, 5);
        assert_eq!(client_connection.receive().unwrap().opcode, 2);

        let bounds = client_connection.receive().unwrap();
        assert_eq!((bounds.sender_id, bounds.opcode), (8, 2));
        let toplevel = client_connection.receive().unwrap();
        assert_eq!((toplevel.sender_id, toplevel.opcode), (8, 0));
        let mut configure = Reader::new(&toplevel.body);
        assert_eq!(configure.int().unwrap(), width as i32);
        assert_eq!(configure.int().unwrap(), height as i32 - 30);
        let mut states = Vec::new();
        states.extend(1u32.to_ne_bytes());
        states.extend(4u32.to_ne_bytes());
        assert_eq!(configure.array().unwrap(), states);
        let surface = client_connection.receive().unwrap();
        assert_eq!((surface.sender_id, surface.opcode), (7, 0));
        assert_ne!(Reader::new(&surface.body).uint().unwrap(), 0);
    }
    assert_eq!(context.last_output_size, (777u64 << 32) | 555);
}

#[test]
fn private_shell_global_streams_state_and_routes_actions() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = Arc::new(Mutex::new(SurfaceList::from(vec![SurfaceSnapshot {
        client_id: 9,
        surface_id: 12,
        width: 40,
        height: 30,
        buffer_size: (40, 30),
        pixels: vec![0; 1200].into(),
        title: "Shell Test".into(),
        app_id: "test.shell".into(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: false,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 10,
        y: 20,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    }])));
    let server_shared = Arc::clone(&shared);
    let input = Arc::new(Mutex::new(InputHub::default()));
    let thread = std::thread::spawn(move || {
        serve_client(
            server_stream,
            u64::MAX,
            true,
            ClientShared {
                bell: Arc::default(),
                surfaces: server_shared,
                presentation: Arc::new(AtomicU64::new(0)),
                keymap: Arc::new(Mutex::new(None)),
                output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                input,
                clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                theme: Arc::default(),
                gpu: GpuShared::default(),
                a11y: Arc::default(),
                sandbox: Arc::default(),
                pending_clients: Arc::default(),
            },
        )
    });
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut shell_global = None;
    for _ in 0..PUBLIC_GLOBALS + 1 {
        let global = client.receive().unwrap();
        let mut reader = Reader::new(&global.body);
        let name = reader.uint().unwrap();
        if reader.string().unwrap() == "crystal_shell_v1" {
            shell_global = Some(name);
        }
    }
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(shell_global.unwrap())
                .string("crystal_shell_v1")
                .uint(1)
                .new_id(3),
        )
        .unwrap();
    client.send(1, 0, Arguments::new().new_id(4)).unwrap();
    // The displays first: one, the focused one, showing workspace 1.
    let screens = client.receive().unwrap();
    assert_eq!(
        (screens.sender_id, screens.opcode),
        (3, protocol::SHELL_EVT_SCREENS)
    );
    let mut reader = Reader::new(&screens.body);
    assert_eq!(reader.uint().unwrap(), 0);
    assert_eq!(reader.array().unwrap().len(), 5 * 4);
    let reset = client.receive().unwrap();
    assert_eq!((reset.sender_id, reset.opcode), (3, 0));
    let window = client.receive().unwrap();
    assert_eq!((window.sender_id, window.opcode), (3, 1));
    let done = client.receive().unwrap();
    assert_eq!((done.sender_id, done.opcode), (3, 2));
    assert_eq!(client.receive().unwrap().sender_id, 4);
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(GLOBAL_COMPOSITOR)
                .string("wl_compositor")
                .uint(4)
                .new_id(5),
        )
        .unwrap();
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(GLOBAL_SHM)
                .string("wl_shm")
                .uint(1)
                .new_id(6),
        )
        .unwrap();
    client.send(5, 0, Arguments::new().new_id(7)).unwrap();
    client
        .send(3, 6, Arguments::new().object(7).uint(2))
        .unwrap();
    let mut panel_file = memfd().unwrap();
    panel_file.write_all(&[0x30, 0x20, 0x10, 0xff]).unwrap();
    client
        .send_fd(6, 0, Arguments::new().new_id(8).int(4), panel_file.as_fd())
        .unwrap();
    client
        .send(
            8,
            0,
            Arguments::new()
                .new_id(9)
                .int(0)
                .int(1)
                .int(1)
                .int(4)
                .uint(1),
        )
        .unwrap();
    client
        .send(7, 1, Arguments::new().object(9).int(0).int(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    for _ in 0..50 {
        if shared.locked().len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(shared.locked()[1].kind, SurfaceKind::Panel);
    client
        .send(7, 1, Arguments::new().object(0).int(0).int(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    for _ in 0..50 {
        if shared.locked().len() == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(shared.locked().len(), 1);
    client
        .send(3, 1, Arguments::new().uint(9).uint(0).uint(12))
        .unwrap();
    for _ in 0..50 {
        if shared.locked()[0].minimized {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(shared.locked()[0].minimized);
    drop(client);
    let _ = thread.join();
}

/// Waits until the server handled everything `client` sent
/// (`wl_display.sync` as `callback`), skipping the events before.
fn roundtrip(client: &mut Connection, callback: u32) {
    client
        .send(1, 0, Arguments::new().new_id(callback))
        .unwrap();
    expect_event(client, callback, 0);
    expect_event(client, 1, 1);
}

/// Reads events until `sender` sends `opcode`, skipping unrelated ones
/// (buffer releases, configures from layout changes).
fn expect_event(client: &mut Connection, sender: u32, opcode: u16) -> Message {
    for _ in 0..64 {
        let event = client.receive().unwrap();
        if (event.sender_id, event.opcode) == (sender, opcode) {
            return event;
        }
    }
    panic!("no event {opcode} from object {sender}");
}

fn wait_for(mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("condition not reached");
}

#[test]
fn presentation_dialog_and_toplevel_icon_protocols() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let bell = Arc::new(Bell::default());
    let shared = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let input = Arc::new(Mutex::new(InputHub::default()));
    let thread = {
        let shared = ClientShared {
            bell: Arc::clone(&bell),
            surfaces: Arc::clone(&shared),
            presentation: Arc::clone(&presentation),
            keymap: Arc::new(Mutex::new(None)),
            output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::clone(&input),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
            sandbox: Arc::default(),
            pending_clients: Arc::default(),
        };
        std::thread::spawn(move || serve_client(server_stream, 7, false, shared))
    };
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let event = client.receive().unwrap();
        let mut reader = Reader::new(&event.body);
        let name = reader.uint().unwrap();
        let interface = reader.string().unwrap().to_owned();
        globals.insert(interface, (name, reader.uint().unwrap()));
    }
    for interface in [
        "wp_presentation",
        "xdg_wm_dialog_v1",
        "xdg_toplevel_icon_manager_v1",
        "xdg_toplevel_drag_manager_v1",
        "wp_viewporter",
        "xdg_wm_base",
    ] {
        assert!(globals.contains_key(interface), "{interface} is advertised");
    }
    let bind = |client: &mut Connection, interface: &str, version: u32, id: u32| {
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(globals[interface].0)
                    .string(interface)
                    .uint(version)
                    .new_id(id),
            )
            .unwrap();
    };
    bind(&mut client, "wl_compositor", 4, 3);
    bind(&mut client, "wl_shm", 1, 4);
    bind(&mut client, "xdg_wm_base", 6, 5);
    bind(&mut client, "wl_output", 4, 6);
    bind(&mut client, "wp_presentation", 1, 7);
    bind(&mut client, "xdg_wm_dialog_v1", 1, 8);
    bind(&mut client, "xdg_toplevel_icon_manager_v1", 1, 9);
    let clock = expect_event(&mut client, 7, 0);
    assert_eq!(
        Reader::new(&clock.body).uint().unwrap(),
        crystal_sys::time::MONOTONIC_CLOCK_ID
    );
    let size = expect_event(&mut client, 9, 0);
    assert_eq!(Reader::new(&size.body).int().unwrap(), 48);
    expect_event(&mut client, 9, 1);

    // One pool: window A 40×30, dialog B 20×10, then a 2×2 icon.
    let icon_pixels = [0xff11_2233u32, 0x8040_2010, 0, 0xffff_ffff];
    let mut file = memfd().unwrap();
    file.set_len(5616).unwrap();
    file.seek(SeekFrom::Start(5600)).unwrap();
    for pixel in icon_pixels {
        file.write_all(&pixel.to_ne_bytes()).unwrap();
    }
    client
        .send_fd(4, 0, Arguments::new().new_id(10).int(5616), file.as_fd())
        .unwrap();
    for (id, offset, width, height) in [(23, 0, 40, 30), (33, 4800, 20, 10), (41, 5600, 2, 2)] {
        client
            .send(
                10,
                0,
                Arguments::new()
                    .new_id(id)
                    .int(offset)
                    .int(width)
                    .int(height)
                    .int(width * 4)
                    .uint(0),
            )
            .unwrap();
    }
    fn configure_and_map(client: &mut Connection, ids: (u32, u32, u32, u32)) -> (i32, i32) {
        let (surface, xdg, toplevel, buffer) = ids;
        client.send(surface, 6, Arguments::new()).unwrap();
        let configure = expect_event(client, toplevel, 0);
        let mut reader = Reader::new(&configure.body);
        let size = (reader.int().unwrap(), reader.int().unwrap());
        let serial = expect_event(client, xdg, 0);
        let serial = Reader::new(&serial.body).uint().unwrap();
        client.send(xdg, 4, Arguments::new().uint(serial)).unwrap();
        client
            .send(surface, 1, Arguments::new().object(buffer).int(0).int(0))
            .unwrap();
        client.send(surface, 6, Arguments::new()).unwrap();
        size
    }
    let snapshot = |surface: u32| {
        shared
            .locked()
            .iter()
            .find(|s| s.surface_id == surface)
            .map(|s| (s.x, s.y, s.width, s.height, s.icon.clone()))
    };

    // Window A.
    client.send(3, 0, Arguments::new().new_id(20)).unwrap();
    client
        .send(5, 2, Arguments::new().new_id(21).object(20))
        .unwrap();
    client.send(21, 1, Arguments::new().new_id(22)).unwrap();
    configure_and_map(&mut client, (20, 21, 22, 23));
    wait_for(|| snapshot(20).is_some());

    // xdg_toplevel_icon_v1: pixels are read when the icon is set and
    // shown from the next commit.
    client.send(9, 1, Arguments::new().new_id(40)).unwrap();
    client
        .send(40, 2, Arguments::new().object(41).int(1))
        .unwrap();
    client
        .send(40, 1, Arguments::new().string("firefox"))
        .unwrap();
    client
        .send(9, 2, Arguments::new().object(22).object(40))
        .unwrap();
    client.send(40, 0, Arguments::new()).unwrap();
    assert!(snapshot(20).unwrap().4.is_none());
    client.send(20, 6, Arguments::new()).unwrap();
    wait_for(|| snapshot(20).unwrap().4.is_some());
    let icon = snapshot(20).unwrap().4.unwrap();
    assert_eq!(icon.name.as_deref(), Some("firefox"));
    assert_eq!((icon.size, &*icon.pixels), (2, &icon_pixels[..]));
    let titlebar = icon.titlebar.as_ref().unwrap();
    assert_eq!(titlebar.len(), 16 * 16);
    assert_eq!(titlebar[0], 0xff11_2233);

    // wp_presentation: a second commit supersedes the first update,
    // and the shown one reports the frame's time and sequence.
    client
        .send(7, 1, Arguments::new().object(20).new_id(50))
        .unwrap();
    client.send(20, 6, Arguments::new()).unwrap();
    client
        .send(7, 1, Arguments::new().object(20).new_id(51))
        .unwrap();
    client.send(20, 6, Arguments::new()).unwrap();
    expect_event(&mut client, 50, 2);
    let deleted = expect_event(&mut client, 1, 1);
    assert_eq!(Reader::new(&deleted.body).uint().unwrap(), 50);
    // Drawn, then shown: the flip's time, the refresh, the vblank count,
    // and vsync | hw_clock | hw_completion.
    presentation.fetch_add(1, Ordering::Release);
    *bell.shown.locked() = ShownFrame {
        frame: 1,
        shown: Some(crate::desktop::PresentedFrame {
            time: Duration::new(5, 123),
            sequence: 77,
            hardware: true,
            vsync: true,
        }),
        refresh_ns: 16_666_666,
    };
    client.send(1, 0, Arguments::new().new_id(52)).unwrap();
    let sync = expect_event(&mut client, 51, 0);
    assert_eq!(Reader::new(&sync.body).uint().unwrap(), 6);
    let presented = expect_event(&mut client, 51, 1);
    let mut reader = Reader::new(&presented.body);
    let fields: Vec<u32> = (0..7).map(|_| reader.uint().unwrap()).collect();
    assert_eq!(fields, [0, 5, 123, 16_666_666, 0, 77, 7]);
    let deleted = expect_event(&mut client, 1, 1);
    assert_eq!(Reader::new(&deleted.body).uint().unwrap(), 51);

    // Dialog B: transient for A and modal. It floats at its own size,
    // opens centred over A, and takes A's focus.
    client.send(3, 0, Arguments::new().new_id(30)).unwrap();
    client
        .send(5, 2, Arguments::new().new_id(31).object(30))
        .unwrap();
    client.send(31, 1, Arguments::new().new_id(32)).unwrap();
    client.send(32, 1, Arguments::new().object(22)).unwrap();
    client
        .send(8, 1, Arguments::new().new_id(34).object(32))
        .unwrap();
    client.send(34, 1, Arguments::new()).unwrap();
    assert_eq!(configure_and_map(&mut client, (30, 31, 32, 33)), (0, 0));
    wait_for(|| snapshot(30).is_some());
    let parent = snapshot(20).unwrap();
    let dialog = snapshot(30).unwrap();
    assert_eq!((dialog.0, dialog.1), (parent.0 + 10, parent.1 + 10));
    {
        let mut hub = input.locked();
        let window = hub.wm.window((7, 30)).unwrap();
        assert_eq!((window.parent, window.modal), (Some((7, 20)), true));
        assert!(window.floating);
        assert_eq!(hub.wm.focused(), Some((7, 30)));
        assert_eq!(hub.keyboard_focus, Some((7, 30)));
        hub.wm.set_focused(Some((7, 20)));
        assert_eq!(hub.wm.focused(), Some((7, 30)));
        assert!(hub.wm.stacking_key((7, 30)) > hub.wm.stacking_key((7, 20)));
    }
    // Unsetting modal returns the focus rule to normal.
    client.send(34, 2, Arguments::new()).unwrap();
    wait_for(|| input.locked().wm.window((7, 30)).is_some_and(|w| !w.modal));

    // A second xdg_dialog_v1 for the same toplevel is fatal.
    client
        .send(8, 1, Arguments::new().new_id(35).object(32))
        .unwrap();
    assert!(thread.join().unwrap().is_err());
}

/// A mapped surface for the drag tests.
fn drag_window(client_id: u64, surface_id: u32, x: i32) -> SurfaceSnapshot {
    SurfaceSnapshot {
        client_id,
        surface_id,
        width: 100,
        height: 100,
        buffer_size: (100, 100),
        pixels: vec![0; 10_000].into(),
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
        y: 0,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
        argb: false,
        glass_regions: Vec::new().into(),
        history: DamageHistory::default(),
        dmabuf: None,
        source_offset: (0, 0),
        buffer_transform: crate::desktop::BufferTransform::NORMAL,
        pixel_bounds: None,
        packed: None,
        client_decorated: true,
        icon: None,
        input_region: None,
        color: None,
        alpha_multiplier: u32::MAX,
        hints: Default::default(),
        jelly: Default::default(),
        anchor: None,
    }
}

/// A server whose pointer rests at (10, 10) over client 81's surface 7.
fn drag_server(surfaces: Vec<SurfaceSnapshot>) -> InnerServer {
    let surfaces = Arc::new(Mutex::new(surfaces.into()));
    let server = InnerServer {
        bell: Arc::new(Bell::default()),
        stop_waker: Arc::new(Waker::new().unwrap()),
        path: PathBuf::from("/tmp/crystal-inner-toplevel-drag-test-nonexistent"),
        display_name: "test".into(),
        surfaces,
        stop: Arc::new(AtomicBool::new(false)),
        thread: None,
        presentation: Arc::new(AtomicU64::new(0)),
        keymap: Arc::new(Mutex::new(None)),
        repeat: Mutex::new(DEFAULT_REPEAT),
        output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::new(Mutex::new(InputHub {
            pointer_focus: Some((81, 7)),
            pointer_x: 10.0,
            pointer_y: 10.0,
            ..InputHub::default()
        })),
        clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
        theme: Arc::default(),
        protocol_errors: Arc::new(AtomicU64::new(0)),
        gpu: GpuShared::default(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
        atspi_bus: Mutex::new(None),
    };
    server.input.locked().wm.set_layout_mode(
        LayoutMode::Floating,
        (800, 600),
        (0, 0),
        Instant::now(),
    );
    server
}

/// Connects a client with a seat, data device 5, and surface 7 bound.
fn connect_drag_client(
    server: &InnerServer,
    client_id: u64,
) -> (Connection, std::thread::JoinHandle<io::Result<()>>) {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, client_id, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    for _ in 0..PUBLIC_GLOBALS {
        client.receive().unwrap();
    }
    for (name, interface, version, id) in [
        (GLOBAL_SEAT, "wl_seat", 7, 3),
        (GLOBAL_DATA_DEVICE_MANAGER, "wl_data_device_manager", 3, 4),
        (GLOBAL_COMPOSITOR, "wl_compositor", 4, 6),
        (GLOBAL_XDG_WM_BASE, "xdg_wm_base", 6, 10),
        (GLOBAL_TOPLEVEL_DRAG, "xdg_toplevel_drag_manager_v1", 1, 13),
    ] {
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(name)
                    .string(interface)
                    .uint(version)
                    .new_id(id),
            )
            .unwrap();
    }
    client.send(3, 0, Arguments::new().new_id(9)).unwrap();
    client
        .send(4, 1, Arguments::new().new_id(5).object(3))
        .unwrap();
    client.send(6, 0, Arguments::new().new_id(7)).unwrap();
    // Input forwarded before the server made the pointer would be
    // dropped: wait for it to handle all of the above.
    roundtrip(&mut client, 98);
    (client, thread)
}

#[test]
fn windows_are_suspended_while_locked_and_resume_at_unlock() {
    let server = drag_server(vec![drag_window(81, 7, 0)]);
    // Brings the window into the window manager.
    server.forward_input(InputEvent::PointerMotion { x: 10.0, y: 10.0 });
    assert!(!server.input.locked().suspended.contains(&(81, 7)));
    server.set_session_locked(true);
    assert!(server.input.locked().suspended.contains(&(81, 7)));
    server.set_session_locked(false);
    assert!(!server.input.locked().suspended.contains(&(81, 7)));
}

#[test]
fn a_finger_on_a_client_title_bar_moves_its_window() {
    const TOUCH: u32 = 20;
    let server = drag_server(vec![drag_window(81, 7, 0)]);
    server.set_touch_available(true);
    let (mut client, thread) = connect_drag_client(&server, 81);
    client
        .send(10, 2, Arguments::new().new_id(11).object(7))
        .unwrap();
    client.send(11, 1, Arguments::new().new_id(12)).unwrap();
    client.send(3, 2, Arguments::new().new_id(TOUCH)).unwrap();
    roundtrip(&mut client, 97);
    server.forward_input(InputEvent::TouchDown {
        id: 3,
        x: 20.0,
        y: 30.0,
    });
    let down = expect_event(&mut client, TOUCH, 0);
    let serial = Reader::new(&down.body).uint().unwrap();
    // xdg_toplevel.move with the touch's serial.
    client
        .send(12, 5, Arguments::new().object(3).uint(serial))
        .unwrap();
    roundtrip(&mut client, 96);
    assert!(server.input.locked().dragging.is_some());
    server.forward_input(InputEvent::TouchMotion {
        id: 3,
        x: 70.0,
        y: 50.0,
    });
    let position = || {
        server
            .surfaces
            .locked()
            .iter()
            .find(|s| s.client_id == 81)
            .map(|s| (s.x, s.y))
            .unwrap()
    };
    assert_eq!(position(), (50, 20));
    server.forward_input(InputEvent::TouchUp { id: 3 });
    assert!(server.input.locked().dragging.is_none());
    assert!(server.input.locked().contact_drag.is_none());
    // The drag took the finger over: the client hears no more of it.
    client.send(1, 0, Arguments::new().new_id(95)).unwrap();
    loop {
        let event = client.receive().unwrap();
        assert_ne!(event.sender_id, TOUCH, "touch event after the drag began");
        if event.sender_id == 95 {
            break;
        }
    }
    // A late move naming the lifted finger starts nothing.
    client
        .send(12, 5, Arguments::new().object(3).uint(serial))
        .unwrap();
    roundtrip(&mut client, 94);
    assert!(server.input.locked().dragging.is_none());
    drop(client);
    thread.join().unwrap().ok();
}

#[test]
fn toplevel_drag_moves_the_window_and_skips_it_as_a_target() {
    let server = drag_server(vec![drag_window(82, 7, 200), drag_window(81, 7, 0)]);
    let connect = |client_id: u64| connect_drag_client(&server, client_id);
    let (mut source, source_thread) = connect(81);
    let (mut target, target_thread) = connect(82);
    // The source's surface 7 is an xdg_toplevel; attach it to a drag.
    source
        .send(10, 2, Arguments::new().new_id(11).object(7))
        .unwrap();
    source.send(11, 1, Arguments::new().new_id(12)).unwrap();
    source.send(4, 0, Arguments::new().new_id(8)).unwrap();
    source
        .send(8, 0, Arguments::new().string("application/x-tab"))
        .unwrap();
    source.send(8, 2, Arguments::new().uint(2)).unwrap();
    source
        .send(13, 1, Arguments::new().new_id(14).object(8))
        .unwrap();
    source
        .send(14, 1, Arguments::new().object(12).int(5).int(6))
        .unwrap();
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    let grab = expect_event(&mut source, 9, 3);
    let serial = Reader::new(&grab.body).uint().unwrap();
    source
        .send(
            5,
            0,
            Arguments::new().object(8).object(7).object(0).uint(serial),
        )
        .unwrap();
    wait_for(|| {
        server
            .clipboard
            .locked()
            .drag
            .as_ref()
            .is_some_and(|drag| drag.toplevel.is_some())
    });
    // The window follows the pointer at the attach offset, and the
    // window under it (not the dragged one) is the drop target.
    server.forward_input(InputEvent::PointerMotion { x: 220.0, y: 30.0 });
    let position = |client: u64| {
        server
            .surfaces
            .locked()
            .iter()
            .find(|s| s.client_id == client)
            .map(|s| (s.x, s.y))
            .unwrap()
    };
    // The dragged window now covers the pointer, yet the target is the
    // window beneath it.
    assert_eq!(position(81), (215, 24));
    assert_eq!(position(82), (200, 0));
    let enter = expect_event(&mut target, 5, 1);
    let mut reader = Reader::new(&enter.body);
    let _serial = reader.uint().unwrap();
    assert_eq!(reader.uint().unwrap(), 7);
    // After the drop the window stays where it was dragged, and the
    // drag object may be destroyed.
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    expect_event(&mut source, 8, 3);
    source.send(14, 0, Arguments::new()).unwrap();
    server.forward_input(InputEvent::PointerMotion { x: 400.0, y: 300.0 });
    assert_eq!(position(81), (215, 24));
    // A source used for a toplevel drag cannot become a selection.
    source.send(4, 0, Arguments::new().new_id(15)).unwrap();
    source
        .send(15, 0, Arguments::new().string("text/plain"))
        .unwrap();
    source
        .send(13, 1, Arguments::new().new_id(16).object(15))
        .unwrap();
    source
        .send(5, 1, Arguments::new().object(15).uint(serial))
        .unwrap();
    assert!(source_thread.join().unwrap().is_err());
    drop(target);
    target_thread.join().unwrap().ok();
}

#[test]
fn ctrl_during_a_drag_makes_the_drop_a_copy() {
    let server = drag_server(vec![drag_window(82, 7, 200), drag_window(81, 7, 0)]);
    let (mut source, source_thread) = connect_drag_client(&server, 81);
    let (mut target, target_thread) = connect_drag_client(&server, 82);
    source.send(4, 0, Arguments::new().new_id(8)).unwrap();
    source
        .send(8, 0, Arguments::new().string("text/uri-list"))
        .unwrap();
    source.send(8, 2, Arguments::new().uint(3)).unwrap();
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    let grab = expect_event(&mut source, 9, 3);
    let serial = Reader::new(&grab.body).uint().unwrap();
    source
        .send(
            5,
            0,
            Arguments::new().object(8).object(7).object(0).uint(serial),
        )
        .unwrap();
    wait_for(|| server.clipboard.locked().drag.is_some());
    server.forward_input(InputEvent::PointerMotion { x: 220.0, y: 30.0 });
    let enter = expect_event(&mut target, 5, 1);
    let mut reader = Reader::new(&enter.body);
    for _ in 0..4 {
        reader.uint().unwrap();
    }
    let offer = reader.uint().unwrap();
    // The target accepts copy and move and prefers move: a move.
    target
        .send(offer, 4, Arguments::new().uint(3).uint(2))
        .unwrap();
    let action = |target: &mut Connection| {
        Reader::new(&expect_event(target, offer, 2).body)
            .uint()
            .unwrap()
    };
    assert_eq!(action(&mut target), 2);
    // Ctrl makes it a copy, though the target has no keyboard focus.
    let modifiers = |depressed| InputEvent::Modifiers {
        depressed,
        latched: 0,
        locked: 0,
        group: 0,
    };
    server.forward_input(modifiers(4));
    assert_eq!(action(&mut target), 1);
    server.forward_input(modifiers(0));
    assert_eq!(action(&mut target), 2);
    drop(source);
    drop(target);
    source_thread.join().unwrap().ok();
    target_thread.join().unwrap().ok();
}

#[test]
fn drag_icon_committed_before_the_drag_is_never_the_drop_target() {
    // Client 81's surface 15 was committed without a role before it became
    // the drag icon (as crystal-ui does), so it was mapped as a window and
    // sits under the pointer.
    let mut icon = drag_window(81, 15, 200);
    icon.y = 20;
    let server = drag_server(vec![drag_window(82, 7, 200), drag_window(81, 7, 0), icon]);
    let (mut source, source_thread) = connect_drag_client(&server, 81);
    let (mut target, target_thread) = connect_drag_client(&server, 82);
    source.send(6, 0, Arguments::new().new_id(15)).unwrap();
    source.send(4, 0, Arguments::new().new_id(8)).unwrap();
    source
        .send(8, 0, Arguments::new().string("text/uri-list"))
        .unwrap();
    source.send(8, 2, Arguments::new().uint(3)).unwrap();
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    let grab = expect_event(&mut source, 9, 3);
    let serial = Reader::new(&grab.body).uint().unwrap();
    source
        .send(
            5,
            0,
            Arguments::new().object(8).object(7).object(15).uint(serial),
        )
        .unwrap();
    wait_for(|| server.clipboard.locked().drag.is_some());
    let icon = server
        .surfaces
        .locked()
        .iter()
        .find(|s| (s.client_id, s.surface_id) == (81, 15))
        .map(|s| s.kind);
    assert_eq!(icon, Some(SurfaceKind::Overlay));
    // The window under the icon is the target.
    server.forward_input(InputEvent::PointerMotion { x: 220.0, y: 30.0 });
    let enter = expect_event(&mut target, 5, 1);
    let mut reader = Reader::new(&enter.body);
    let _serial = reader.uint().unwrap();
    assert_eq!(reader.uint().unwrap(), 7);
    drop(source);
    drop(target);
    source_thread.join().unwrap().ok();
    target_thread.join().unwrap().ok();
}

pub(super) fn memfd() -> io::Result<File> {
    crystal_sys::shm::memfd("crystal-inner-test")
}

#[test]
fn media_keys_go_to_the_shell_and_never_to_the_focused_window() {
    let server = test_server(Vec::new());
    server.input.locked().keyboard_focus = Some((7, 1));
    for (key, pressed) in [
        (115, true),
        (115, true),
        (115, false),
        (30, true),
        (224, true),
    ] {
        server.forward_input(InputEvent::Key { key, pressed });
    }
    let hub = server.input.locked();
    assert_eq!(hub.media_keys, [115, 115, 224]);
    let keys: Vec<u32> = hub.queues[&7]
        .iter()
        .filter_map(|event| match event {
            RoutedInput::Key { key, .. } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(keys, [30]);
}

/// Super+Alt keys belong to a listening screen reader: apps see
/// neither press nor release, Start does not open, and without a reader
/// (or while locked) the keys reach the focused window as before.
#[test]
fn screen_reader_keys_reach_only_a_listening_reader() {
    let server = test_server(Vec::new());
    server.input.locked().keyboard_focus = Some((7, 1));
    let app_keys = |server: &InnerServer| -> Vec<(u32, bool)> {
        server
            .input
            .locked()
            .queues
            .get(&7)
            .map(|queue| {
                queue
                    .iter()
                    .filter_map(|event| match event {
                        RoutedInput::Key { key, pressed } => Some((*key, *pressed)),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let chord = |server: &InnerServer, key: u32| {
        for (key, pressed) in [
            (125, true),
            (56, true),
            (key, true),
            (key, false),
            (56, false),
            (125, false),
        ] {
            server.forward_input(InputEvent::Key { key, pressed });
        }
    };
    // No reader: Super+Alt+Right is an ordinary key for the app.
    chord(&server, 106);
    assert!(app_keys(&server).contains(&(106, true)));
    server.input.locked().queues.clear();
    let reader = {
        let mut hub = server.a11y.locked();
        hub.set_policy(
            a11y::A11yPolicy {
                screen_reader: true,
                ..a11y::A11yPolicy::default()
            },
            &[],
        );
        let reader = hub.register_consumer(ConsumerKind::ScreenReader);
        hub.consumer_hello(reader);
        hub.take_consumer_events(reader);
        reader
    };
    chord(&server, 106);
    chord(&server, 35);
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: true,
    });
    chord(&server, 35);
    let commands: Vec<u32> = server
        .a11y
        .locked()
        .take_consumer_events(reader)
        .into_iter()
        .filter_map(|event| match event {
            a11y::ConsumerEvent::Command(command) => Some(command),
            _ => None,
        })
        .collect();
    assert_eq!(
        commands,
        [
            a11y::wire::COMMAND_NEXT,
            a11y::wire::COMMAND_NEXT_HEADING,
            a11y::wire::COMMAND_PREVIOUS_HEADING
        ]
    );
    assert!(
        app_keys(&server)
            .iter()
            .all(|&(key, _)| !matches!(key, 106 | 35)),
        "{:?}",
        app_keys(&server)
    );
    assert_eq!(server.take_panel_request(), None, "Start stayed shut");
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: false,
    });
    // Locked: the reader hears nothing and the keys pass on as before
    // (the lock screen takes them).
    server.input.locked().queues.clear();
    server.set_a11y_gate(true, true);
    server.a11y.locked().take_consumer_events(reader);
    chord(&server, 106);
    assert!(server.a11y.locked().take_consumer_events(reader).is_empty());
    assert!(app_keys(&server).contains(&(106, true)));
}

#[test]
fn frames_and_pointer_motion_wake_only_the_clients_involved() {
    let panel = Rect {
        x: 0,
        y: 560,
        width: 800,
        height: 40,
    };
    let server = test_server(vec![shell_surface(
        1,
        SurfaceKind::Panel,
        panel,
        vec![0xff00_0000; 800 * 40],
    )]);
    let app = server.bell.register(7).unwrap();
    let shell = server.bell.register(SHELL_CLIENT).unwrap();
    // A frame wakes the client waiting on it, once, and no one else.
    server.bell.wait_for_frame(7);
    server.presented();
    assert!(app.drain());
    assert!(!shell.drain());
    server.presented();
    assert!(!app.drain());
    // Motion over the taskbar concerns the shell alone.
    for x in [100.0, 120.0] {
        server.forward_input(InputEvent::PointerMotion { x, y: 580.0 });
        assert!(shell.drain());
        server.input.locked().queues.clear();
    }
    assert!(!app.drain());
    // Other input still reaches everyone.
    server.forward_input(InputEvent::Key {
        key: 30,
        pressed: true,
    });
    assert!(app.drain());
    assert!(shell.drain());
}

#[test]
fn only_content_requests_skip_waking_peers() {
    let objects = HashMap::from([
        (1, Object::Display),
        (
            4,
            Object::Surface {
                attached: None,
                role: None,
                frame_callbacks: Vec::new(),
                glass_regions: Vec::new(),
                glass_dirty: false,
                buffer_scale: 1,
                pending_buffer_scale: 1,
                damage: None,
                surface_damage: None,
                version: 6,
            },
        ),
        (
            15,
            Object::Region {
                rectangles: Vec::new(),
            },
        ),
    ]);
    let request = |sender_id, opcode| Message {
        sender_id,
        opcode,
        body: Vec::new(),
        fds: Default::default(),
    };
    // attach, damage, frame, commit, damage_buffer; a region; sync.
    for (sender, opcode) in [(4, 1), (4, 2), (4, 3), (4, 6), (4, 9), (15, 1), (1, 0)] {
        assert!(content_only_request(&objects, &request(sender, opcode)));
    }
    // wl_surface.destroy, wl_display.get_registry, an unknown object.
    for (sender, opcode) in [(4, 0), (1, 1), (99, 0)] {
        assert!(!content_only_request(&objects, &request(sender, opcode)));
    }
}

/// An input hub in floating layout mode.
fn floating_hub() -> InputHub {
    let mut hub = InputHub::default();
    hub.wm
        .set_layout_mode(LayoutMode::Floating, (800, 600), (0, 0), Instant::now());
    hub
}

pub(super) fn test_server(surfaces: Vec<SurfaceSnapshot>) -> InnerServer {
    InnerServer {
        bell: Arc::default(),
        stop_waker: Arc::new(Waker::new().unwrap()),
        path: PathBuf::from("/tmp/crystal-inner-routing-test-nonexistent"),
        display_name: "test".into(),
        surfaces: Arc::new(Mutex::new(surfaces.into())),
        stop: Arc::new(AtomicBool::new(false)),
        thread: None,
        presentation: Arc::new(AtomicU64::new(0)),
        keymap: Arc::new(Mutex::new(None)),
        repeat: Mutex::new(DEFAULT_REPEAT),
        output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::new(Mutex::new(InputHub::default())),
        clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
        theme: Arc::default(),
        protocol_errors: Arc::new(AtomicU64::new(0)),
        gpu: GpuShared::default(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
        atspi_bus: Mutex::new(None),
    }
}

pub(super) fn shell_surface(
    id: u32,
    kind: SurfaceKind,
    rect: Rect,
    pixels: Vec<u32>,
) -> SurfaceSnapshot {
    SurfaceSnapshot {
        client_id: SHELL_CLIENT,
        surface_id: id,
        width: rect.width,
        height: rect.height,
        buffer_size: (rect.width, rect.height),
        pixels: pixels.into(),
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
        x: rect.x,
        y: rect.y,
        workspace: 0,
        minimized: false,
        kind,
        argb: true,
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

#[test]
fn hit_testing_follows_stacking_transparent_glass_and_input_regions() {
    let rect = Rect {
        x: 100,
        y: 100,
        width: 400,
        height: 400,
    };
    let window = SurfaceSnapshot {
        client_id: 5,
        kind: SurfaceKind::Application,
        argb: false,
        ..shell_surface(
            1,
            SurfaceKind::Application,
            rect,
            vec![0xff00_0000; 160_000],
        )
    };
    // A dock whose left half is transparent, inserted before the window.
    let mut dock = vec![0x8000_0000u32; 200 * 50];
    for row in dock.chunks_mut(200) {
        row[..100].fill(0);
    }
    let dock = shell_surface(
        2,
        SurfaceKind::Panel,
        Rect {
            x: 200,
            y: 450,
            width: 200,
            height: 50,
        },
        dock,
    );
    let surfaces = vec![dock, window.clone()];
    let wm = WindowManager::new();
    // The panel draws above the window even though it was created first.
    assert_eq!(
        hit_window(&surfaces, &wm, 0, 350.0, 470.0).unwrap().0,
        SHELL_CLIENT
    );
    // Its transparent half lets the click reach the window below.
    assert_eq!(hit_window(&surfaces, &wm, 0, 250.0, 470.0).unwrap().0, 5);

    // Firefox draws into a subsurface with an empty input region; GTK
    // only handles clicks on the window surface under it.
    let content = SurfaceSnapshot {
        client_id: 5,
        argb: false,
        input_region: Some(InputRegion::from(&[(0, 0, 50, 50)][..])),
        ..shell_surface(2, SurfaceKind::Subsurface, rect, vec![0xff00_0000; 160_000])
    };
    let surfaces = vec![window.clone(), content.clone()];
    assert_eq!(hit_window(&surfaces, &wm, 0, 300.0, 300.0).unwrap().1, 1);
    assert_eq!(hit_window(&surfaces, &wm, 0, 120.0, 120.0).unwrap().1, 2);
    let empty = SurfaceSnapshot {
        input_region: Some(InputRegion::from(&[][..])),
        ..content
    };
    let surfaces = vec![window, empty];
    assert_eq!(hit_window(&surfaces, &wm, 0, 120.0, 120.0).unwrap().1, 1);
}

#[test]
fn subsurfaces_stack_move_and_hide_with_their_window() {
    // Tor Browser draws its page in a subsurface: it must stay under
    // windows above the browser and follow drags without a commit.
    let rect = |x| Rect {
        x,
        y: 100,
        width: 400,
        height: 400,
    };
    let browser = SurfaceSnapshot {
        client_id: 5,
        argb: false,
        ..shell_surface(1, SurfaceKind::Application, rect(100), vec![0; 0])
    };
    let page = SurfaceSnapshot {
        client_id: 5,
        argb: false,
        anchor: Some(SubsurfaceAnchor {
            root: 1,
            offset: (0, 40),
            z: 1,
        }),
        ..shell_surface(2, SurfaceKind::Subsurface, rect(100), vec![0; 0])
    };
    let other = SurfaceSnapshot {
        client_id: 6,
        argb: false,
        ..shell_surface(1, SurfaceKind::Application, rect(300), vec![0; 0])
    };
    let mut wm = WindowManager::new();
    let now = Instant::now();
    for id in [(5, 1), (6, 1)] {
        wm.insert_window(id, rect(0), (1920, 1080), (0, 0), now);
    }
    wm.set_focused(Some((6, 1)));
    let mut surfaces = vec![browser, page, other];
    follow_anchors(&mut surfaces);
    assert_eq!((surfaces[1].x, surfaces[1].y), (100, 140));
    assert_eq!(hit_window(&surfaces, &wm, 0, 350.0, 300.0).unwrap().0, 6);
    assert_eq!(hit_window(&surfaces, &wm, 0, 150.0, 300.0).unwrap().1, 2);
    let keys = stack_keys(&wm, &surfaces);
    assert!(keys[0] < keys[1] && keys[1] < keys[2]);

    surfaces[0].x = 900;
    follow_anchors(&mut surfaces);
    assert_eq!((surfaces[1].x, surfaces[1].y), (900, 140));

    surfaces[0].minimized = true;
    assert!(hit_window(&surfaces, &wm, 0, 950.0, 300.0).is_none());
}

#[test]
fn popup_positioner_applies_anchor_gravity_and_output_adjustments() {
    // A GTK submenu: the item's top-right corner, growing right and down.
    let submenu = PositionerState {
        size: Some((200, 300)),
        anchor_rect: Some((10, 40, 180, 30)),
        anchor: 7,
        gravity: 8,
        ..PositionerState::default()
    };
    assert_eq!(popup_geometry(&submenu, None), (190, 40, 200, 300));
    // A menu-bar menu: under the button, growing down and right.
    let menu = PositionerState {
        anchor: 6,
        gravity: 8,
        ..submenu.clone()
    };
    assert_eq!(popup_geometry(&menu, None), (10, 70, 200, 300));
    // A centred tooltip above its anchor.
    let tooltip = PositionerState {
        anchor: 1,
        gravity: 1,
        ..submenu
    };
    assert_eq!(popup_geometry(&tooltip, None), (0, -260, 200, 300));

    // The parent sits at (1700, 700) on a 1920x1080 output.
    let bounds = Some(Rect {
        x: -1700,
        y: -700,
        width: 1920,
        height: 1080,
    });
    let submenu = PositionerState {
        size: Some((200, 300)),
        anchor_rect: Some((0, 100, 180, 30)),
        anchor: 7,
        gravity: 8,
        ..PositionerState::default()
    };
    // No adjustments allowed: left where the client asked.
    assert_eq!(popup_geometry(&submenu, bounds), (180, 100, 200, 300));
    // Flip opens it to the left of the item and upward from its
    // bottom edge.
    let adjusted = PositionerState {
        constraint_adjustment: 4 | 8 | 1 | 2,
        ..submenu.clone()
    };
    assert_eq!(popup_geometry(&adjusted, bounds), (-200, -170, 200, 300));
    // Slide only: pushed in from the right edge.
    let slid = PositionerState {
        constraint_adjustment: 1 | 2,
        ..submenu.clone()
    };
    assert_eq!(popup_geometry(&slid, bounds), (20, 80, 200, 300));
    // Too tall to fit at all: slide keeps the top visible, resize
    // trims the rest.
    let tall = PositionerState {
        size: Some((200, 2000)),
        constraint_adjustment: 2 | 32,
        ..submenu
    };
    assert_eq!(popup_geometry(&tall, bounds), (180, -700, 200, 1080));
}

#[test]
fn window_popups_stack_above_the_taskbar_and_fullscreen_windows() {
    let rect = |y| Rect {
        x: 0,
        y,
        width: 200,
        height: 200,
    };
    let mut wm = WindowManager::new();
    let now = Instant::now();
    wm.insert_window((5, 1), rect(0), (1920, 1080), (0, 0), now);
    let window = SurfaceSnapshot {
        client_id: 5,
        ..shell_surface(1, SurfaceKind::Application, rect(0), vec![0; 0])
    };
    let menu = SurfaceSnapshot {
        client_id: 5,
        ..shell_surface(2, SurfaceKind::Popup, rect(1000), vec![0; 0])
    };
    let taskbar = shell_surface(3, SurfaceKind::Panel, rect(1032), vec![0; 0]);
    let tray = shell_surface(4, SurfaceKind::TrayPopup, rect(800), vec![0; 0]);
    let key = |surface: &SurfaceSnapshot, wm: &WindowManager| surface_stack_key(wm, surface);
    assert!(key(&menu, &wm) > key(&taskbar, &wm));
    assert!(key(&menu, &wm) > key(&window, &wm));
    assert!(key(&menu, &wm) < key(&tray, &wm));

    wm.window_mut((5, 1)).unwrap().fullscreen = true;
    let window = SurfaceSnapshot {
        fullscreen: true,
        ..window
    };
    assert!(key(&window, &wm) > key(&taskbar, &wm));
    assert!(key(&menu, &wm) > key(&window, &wm));
}

#[test]
fn gpu_buffer_popups_and_subsurfaces_take_clicks_without_cpu_pixels() {
    // Chromium draws menus in popups and bubbles (the extensions menu)
    // in subsurfaces.
    for kind in [SurfaceKind::Popup, SurfaceKind::Subsurface] {
        let window = SurfaceSnapshot {
            client_id: 5,
            argb: false,
            ..shell_surface(
                1,
                SurfaceKind::Application,
                Rect {
                    x: 0,
                    y: 0,
                    width: 400,
                    height: 400,
                },
                vec![0xff00_0000; 160_000],
            )
        };
        // A browser menu in a dma-buf: Crystal holds no pixels of it.
        let fd = OwnedFd::from(memfd().unwrap());
        let menu = SurfaceSnapshot {
            client_id: 5,
            pixels: Arc::from([]),
            dmabuf: Some(Arc::new(ClientBuffer::new(crystal_sys::gpu::Dmabuf {
                width: 100,
                height: 100,
                format: crystal_sys::gpu::Format::Argb8888,
                modifier: 0,
                planes: vec![crystal_sys::gpu::DmabufPlane {
                    fd,
                    offset: 0,
                    stride: 400,
                }],
            }))),
            ..shell_surface(
                2,
                kind,
                Rect {
                    x: 50,
                    y: 50,
                    width: 100,
                    height: 100,
                },
                Vec::new(),
            )
        };
        let surfaces = vec![window, menu];
        let wm = WindowManager::new();
        assert_eq!(
            hit_window(&surfaces, &wm, 0, 80.0, 80.0).unwrap().1,
            2,
            "{kind:?}"
        );
    }
}

#[test]
fn shell_panels_are_modal_grab_the_keyboard_and_close_on_outside_clicks() {
    let start = shell_surface(
        3,
        SurfaceKind::TrayPopup,
        Rect {
            x: 100,
            y: 100,
            width: 200,
            height: 200,
        },
        vec![0xc000_0000; 40_000],
    );
    let server = test_server(vec![start]);
    let tap = |server: &InnerServer| {
        for pressed in [true, false] {
            server.forward_input(InputEvent::Key { key: 125, pressed });
        }
    };
    tap(&server);
    assert_eq!(
        server.input.locked().active_panel,
        Some(protocol::PANEL_START)
    );
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_START));
    // The shell confirms Start and takes the keyboard for its search.
    set_keyboard_grab(&mut server.input.locked(), Some((SHELL_CLIENT, 3)));
    server.forward_input(InputEvent::Key {
        key: 20,
        pressed: true,
    });
    assert!(
        server.input.locked().queues[&SHELL_CLIENT]
            .iter()
            .any(|event| matches!(event, RoutedInput::Key { key: 20, .. }))
    );
    server.forward_input(InputEvent::PointerMotion { x: 150.0, y: 150.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    assert!(server.input.locked().active_panel.is_some());
    assert!(
        server.input.locked().queues[&SHELL_CLIENT]
            .iter()
            .any(|event| matches!(event, RoutedInput::PointerButton { pressed: true, .. }))
    );
    server.forward_input(InputEvent::PointerMotion { x: 500.0, y: 500.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    assert_eq!(server.input.locked().active_panel, None);
    assert_eq!(server.input.locked().keyboard_grab, None);
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));
    // Super used as a modifier is not a tap.
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 3,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: false,
    });
    assert_eq!(server.input.locked().active_panel, None);
    tap(&server);
    assert_eq!(
        server.input.locked().active_panel,
        Some(protocol::PANEL_START)
    );
    tap(&server);
    assert_eq!(server.input.locked().active_panel, None);
}

/// Closing Start with Super hands the keyboard back before the modifiers
/// change, so the shell never hears Super go up. The next time it gets the
/// keyboard it must be told, or its search ignores every letter.
#[test]
fn reopened_start_does_not_think_super_is_still_held() {
    const SUPER: u32 = 1 << 6;
    let server = test_server(Vec::new());
    server.input.locked().keyboard_focus = Some((7, 1));
    // As the seat reports it: the key, then the modifiers.
    let tap = || {
        for (pressed, depressed) in [(true, SUPER), (false, 0)] {
            server.forward_input(InputEvent::Key { key: 125, pressed });
            server.forward_input(InputEvent::Modifiers {
                depressed,
                latched: 0,
                locked: 0,
                group: 0,
            });
        }
    };
    // What the shell believes after reading all it was sent.
    let shell_modifiers = || {
        server.input.locked().queues[&SHELL_CLIENT]
            .iter()
            .filter_map(|event| match event {
                RoutedInput::Modifiers { depressed, .. } => Some(*depressed),
                _ => None,
            })
            .next_back()
    };
    tap();
    set_keyboard_grab(&mut server.input.locked(), Some((SHELL_CLIENT, 3)));
    tap();
    assert_eq!(server.input.locked().keyboard_grab, None);
    // The focused window closes.
    set_keyboard_focus(&mut server.input.locked(), None);
    tap();
    set_keyboard_grab(&mut server.input.locked(), Some((SHELL_CLIENT, 4)));
    assert_eq!(shell_modifiers(), Some(0));
}

/// A window focused while a modifier is held learns of it right after
/// `enter`, whichever way the focus moves.
#[test]
fn keyboard_enter_is_followed_by_the_current_modifiers() {
    let mut hub = InputHub {
        depressed_modifiers: 1 << 2,
        locked_modifiers: 1 << 4,
        ..InputHub::default()
    };
    set_keyboard_focus(&mut hub, Some((7, 1)));
    set_keyboard_grab(&mut hub, Some((SHELL_CLIENT, 3)));
    for (client, surface) in [(7, 1), (SHELL_CLIENT, 3)] {
        let events: Vec<_> = hub.queues[&client].iter().take(2).collect();
        assert!(matches!(
            events[..],
            [
                RoutedInput::KeyboardEnter { surface: entered },
                RoutedInput::Modifiers {
                    depressed: 4,
                    locked: 16,
                    ..
                }
            ] if *entered == surface
        ));
    }
}

#[test]
fn linux_dmabuf_feedback_buffers_and_deferred_release() {
    let server = test_server(Vec::new());
    let argb = crystal_sys::gpu::Format::Argb8888.fourcc();
    let device = (226u64 << 8) | 128;
    server
        .enable_dmabuf(device, &[(argb, 0)], &[], None)
        .unwrap();
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 31, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    let extra =
        GPU_GLOBALS + usize::from(crystal_sys::drm::SyncobjDevice::open_device(device).is_ok());
    for _ in 0..PUBLIC_GLOBALS + extra {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        globals.insert(reader.string().unwrap().to_owned(), name);
    }
    for (interface, id, version) in [("wl_compositor", 3, 4), ("zwp_linux_dmabuf_v1", 4, 4)] {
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
    // Default feedback: the format table, the device, one tranche.
    client.register_fd_event(5, 1, 1);
    client.send(4, 2, Arguments::new().new_id(5)).unwrap();
    let events: Vec<Message> = (0..7).map(|_| client.receive().unwrap()).collect();
    let opcodes: Vec<u16> = events.iter().map(|event| event.opcode).collect();
    assert_eq!(opcodes, [1, 2, 4, 5, 6, 3, 0]);
    assert!(events.iter().all(|event| event.sender_id == 5));
    assert_eq!(Reader::new(&events[0].body).uint().unwrap(), 16);
    let mut table = File::from(events[0].fds[0].try_clone().unwrap());
    let mut entry = Vec::new();
    table.seek(SeekFrom::Start(0)).unwrap();
    table.read_to_end(&mut entry).unwrap();
    assert_eq!(&entry[..4], &argb.to_ne_bytes());
    assert_eq!(&entry[8..], &0u64.to_ne_bytes());
    assert_eq!(
        Reader::new(&events[1].body).array().unwrap(),
        &device.to_ne_bytes()
    );
    assert_eq!(Reader::new(&events[3].body).array().unwrap(), &[0, 0]);

    let plane = |client: &mut Connection, params: u32, modifier: u64| {
        let file = memfd().unwrap();
        file.set_len(4 * 4 * 4).unwrap();
        client
            .send_fd(
                params,
                1,
                Arguments::new()
                    .uint(0)
                    .uint(0)
                    .uint(16)
                    .uint((modifier >> 32) as u32)
                    .uint(modifier as u32),
                file.as_fd(),
            )
            .unwrap();
    };
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    client.send(4, 1, Arguments::new().new_id(7)).unwrap();
    plane(&mut client, 7, 0);
    client
        .send(
            7,
            3,
            Arguments::new().new_id(8).int(4).int(4).uint(argb).uint(0),
        )
        .unwrap();
    client
        .send(6, 1, Arguments::new().object(8).int(0).int(0))
        .unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    // A second buffer through the asynchronous `create`.
    client.send(4, 1, Arguments::new().new_id(9)).unwrap();
    plane(&mut client, 9, 0);
    client
        .send(9, 2, Arguments::new().int(4).int(4).uint(argb).uint(0))
        .unwrap();
    let created = client.receive().unwrap();
    assert_eq!((created.sender_id, created.opcode), (9, 0));
    let second = Reader::new(&created.body).uint().unwrap();
    // An unsupported modifier fails without killing the client.
    client.send(4, 1, Arguments::new().new_id(10)).unwrap();
    plane(&mut client, 10, 0x0100_0000_0000_0002);
    client
        .send(10, 2, Arguments::new().int(4).int(4).uint(argb).uint(0))
        .unwrap();
    let failed = client.receive().unwrap();
    assert_eq!((failed.sender_id, failed.opcode), (10, 1));
    // A flag the protocol does not define fails: `create_immed` marks it failed
    // rather than ending the client, and the buffer stays destroyable.
    client.send(4, 1, Arguments::new().new_id(20)).unwrap();
    plane(&mut client, 20, 0);
    client
        .send(
            20,
            3,
            Arguments::new().new_id(21).int(4).int(4).uint(argb).uint(8),
        )
        .unwrap();
    let failed = client.receive().unwrap();
    assert_eq!((failed.sender_id, failed.opcode), (20, 1));
    client.send(21, 0, Arguments::new()).unwrap();
    let deleted = client.receive().unwrap();
    assert_eq!((deleted.sender_id, deleted.opcode), (1, 1));
    // A y-inverted one is created, and drawn flipped.
    client.send(4, 1, Arguments::new().new_id(22)).unwrap();
    plane(&mut client, 22, 0);
    client
        .send(22, 2, Arguments::new().int(4).int(4).uint(argb).uint(1))
        .unwrap();
    let created = client.receive().unwrap();
    assert_eq!((created.sender_id, created.opcode), (22, 0));
    // So is an interlaced, bottom-first one, shown as one progressive frame.
    client.send(4, 1, Arguments::new().new_id(23)).unwrap();
    plane(&mut client, 23, 0);
    client
        .send(23, 2, Arguments::new().int(4).int(4).uint(argb).uint(6))
        .unwrap();
    let created = client.receive().unwrap();
    assert_eq!((created.sender_id, created.opcode), (23, 0));
    {
        let surfaces = server.surfaces.locked();
        let surface = &surfaces[0];
        assert!(surface.pixels.is_empty());
        assert_eq!(surface.buffer_size, (4, 4));
        assert!(surface.dmabuf.is_some());
    }
    assert_eq!(server.buffer_generation(), 0);
    client
        .send(6, 1, Arguments::new().object(second).int(0).int(0))
        .unwrap();
    // Turned by 90 degrees: the dma-buf keeps the transform for the GPU.
    client.send(6, 7, Arguments::new().int(1)).unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    // Round trip: the commit was handled once the callback arrives,
    // and the first buffer was not released yet.
    client.send(1, 0, Arguments::new().new_id(11)).unwrap();
    let done = client.receive().unwrap();
    assert_eq!(done.sender_id, 11);
    assert_eq!(client.receive().unwrap().sender_id, 1);
    assert_eq!(
        server.surfaces.locked()[0].buffer_transform,
        crate::desktop::BufferTransform::new(1)
    );
    let generation = server.buffer_generation();
    assert_eq!(generation, 1);
    // The compositor finished every frame that read the first buffer.
    server.release_buffers(generation);
    let release = client.receive().unwrap();
    assert_eq!((release.sender_id, release.opcode), (8, 0));
    drop(client);
    let _ = thread.join();
}

#[test]
fn window_geometry_crops_client_drawn_shadows() {
    let server = test_server(Vec::new());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 32, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        globals.insert(reader.string().unwrap().to_owned(), name);
    }
    for (interface, id, version) in [
        ("wl_compositor", 3, 4),
        ("wl_shm", 4, 1),
        ("xdg_wm_base", 5, 6),
    ] {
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
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    client
        .send(5, 2, Arguments::new().new_id(7).object(6))
        .unwrap();
    client.send(7, 1, Arguments::new().new_id(8)).unwrap();
    // A 4×4 buffer whose window is the middle 2×2 (a 1px shadow).
    client
        .send(7, 3, Arguments::new().int(1).int(1).int(2).int(2))
        .unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    let mut serial = None;
    while serial.is_none() {
        let message = client.receive().unwrap();
        if message.sender_id == 7 {
            serial = Some(Reader::new(&message.body).uint().unwrap());
        }
    }
    client
        .send(7, 4, Arguments::new().uint(serial.unwrap()))
        .unwrap();
    let mut file = memfd().unwrap();
    let pixels: Vec<u8> = (0..16u32)
        .flat_map(|i| (0xff00_0000 | i).to_ne_bytes())
        .collect();
    file.write_all(&pixels).unwrap();
    client
        .send_fd(4, 0, Arguments::new().new_id(9).int(64), file.as_fd())
        .unwrap();
    client
        .send(
            9,
            0,
            Arguments::new()
                .new_id(10)
                .int(0)
                .int(4)
                .int(4)
                .int(16)
                .uint(0),
        )
        .unwrap();
    client
        .send(6, 1, Arguments::new().object(10).int(0).int(0))
        .unwrap();
    client
        .send(6, 9, Arguments::new().int(0).int(0).int(4).int(4))
        .unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    // The buffer release arrives once the commit was handled.
    while client.receive().unwrap().sender_id != 10 {}
    {
        let surfaces = server.surfaces.locked();
        assert_eq!(surfaces[0].buffer_size, (2, 2));
        assert_eq!(
            &*surfaces[0].pixels,
            &[0xff00_0005, 0xff00_0006, 0xff00_0009, 0xff00_000a]
        );
    }
    drop(client);
    let _ = thread.join();
}

#[test]
fn fullscreen_windows_are_told_what_the_display_scans_out() {
    let server = test_server(Vec::new());
    let argb = crystal_sys::gpu::Format::Argb8888.fourcc();
    let xrgb = crystal_sys::gpu::Format::Xrgb8888.fourcc();
    let device = (226u64 << 8) | 128;
    server
        .enable_dmabuf(
            device,
            &[(argb, 0), (xrgb, 5), (xrgb, 0)],
            &[(xrgb, 0)],
            None,
        )
        .unwrap();
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 31, false, shared));
    let extra =
        GPU_GLOBALS + usize::from(crystal_sys::drm::SyncobjDevice::open_device(device).is_ok());
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS + extra {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        globals.insert(reader.string().unwrap().to_owned(), name);
    }
    for (interface, id, version) in [("wl_compositor", 3, 4), ("zwp_linux_dmabuf_v1", 4, 4)] {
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
    client.register_fd_event(5, 1, 1);
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    client
        .send(4, 3, Arguments::new().new_id(5).object(6))
        .unwrap();
    // The tranches sent: (indices, flags).
    let feedback = |client: &mut Connection| {
        let mut tranches = Vec::new();
        let mut indices = Vec::new();
        loop {
            let event = client.receive().unwrap();
            assert_eq!(event.sender_id, 5);
            match event.opcode {
                5 => {
                    indices = Reader::new(&event.body).array().unwrap().to_vec();
                }
                6 => {
                    let flags = Reader::new(&event.body).uint().unwrap();
                    tranches.push((std::mem::take(&mut indices), flags));
                }
                0 => break tranches,
                _ => {}
            }
        }
    };
    let everything = (vec![0, 0, 1, 0, 2, 0], 0);
    assert_eq!(feedback(&mut client), std::slice::from_ref(&everything));
    let rect = Rect {
        x: 0,
        y: 0,
        width: 4,
        height: 4,
    };
    let mut window = shell_surface(6, SurfaceKind::Application, rect, Vec::new());
    window.client_id = 31;
    window.fullscreen = true;
    server.surfaces.locked().push(window);
    client.send(1, 0, Arguments::new().new_id(7)).unwrap();
    let mut tranches = Vec::new();
    // The callback may come first.
    loop {
        let event = client.receive().unwrap();
        match (event.sender_id, event.opcode) {
            (5, 5) => tranches.push(Reader::new(&event.body).array().unwrap().to_vec()),
            (5, 6) => assert_eq!(
                Reader::new(&event.body).uint().unwrap(),
                u32::from(tranches.len() == 1)
            ),
            (5, 0) => break,
            _ => {}
        }
    }
    assert_eq!(tranches, [vec![2, 0], everything.0]);
    drop(client);
    let _ = thread.join().unwrap();
}

#[test]
fn presentation_hints_are_double_buffered_and_unique() {
    let server = test_server(Vec::new());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 34, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        globals.insert(reader.string().unwrap().to_owned(), name);
    }
    for (interface, id, version) in [
        ("wl_compositor", 3, 4),
        ("wp_content_type_manager_v1", 4, 1),
        ("wp_tearing_control_manager_v1", 5, 1),
    ] {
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
    let mut next_callback = 100;
    let mut roundtrip = |client: &mut Connection| {
        next_callback += 1;
        client
            .send(1, 0, Arguments::new().new_id(next_callback))
            .unwrap();
        while client.receive().unwrap().sender_id != next_callback {}
    };
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    let rect = Rect {
        x: 0,
        y: 0,
        width: 4,
        height: 4,
    };
    let mut window = shell_surface(6, SurfaceKind::Application, rect, Vec::new());
    window.client_id = 34;
    server.surfaces.locked().push(window);
    let hints = || {
        let hints = server.surfaces.locked()[0].hints;
        (hints.content, hints.tearing)
    };
    use crate::desktop::ContentType;
    client
        .send(4, 1, Arguments::new().new_id(7).object(6))
        .unwrap();
    client
        .send(5, 1, Arguments::new().new_id(8).object(6))
        .unwrap();
    client.send(7, 1, Arguments::new().uint(3)).unwrap();
    client.send(8, 0, Arguments::new().uint(1)).unwrap();
    roundtrip(&mut client);
    assert_eq!(hints(), (ContentType::None, false));
    client.send(6, 6, Arguments::new()).unwrap();
    roundtrip(&mut client);
    assert_eq!(hints(), (ContentType::Game, true));
    // Destroying an object resets its hint on commit, and frees the
    // surface for a new one.
    client.send(8, 1, Arguments::new()).unwrap();
    client.send(7, 0, Arguments::new()).unwrap();
    roundtrip(&mut client);
    assert_eq!(hints(), (ContentType::Game, true));
    client.send(6, 6, Arguments::new()).unwrap();
    roundtrip(&mut client);
    assert_eq!(hints(), (ContentType::None, false));
    client
        .send(5, 1, Arguments::new().new_id(9).object(6))
        .unwrap();
    roundtrip(&mut client);
    client
        .send(5, 1, Arguments::new().new_id(10).object(6))
        .unwrap();
    assert!(thread.join().unwrap().is_err());
}

#[test]
fn alpha_modifier_tag_and_bell_follow_their_protocols() {
    let server = test_server(Vec::new());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 34, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        globals.insert(reader.string().unwrap().to_owned(), name);
    }
    for (interface, id, version) in [
        ("wl_compositor", 3, 4),
        ("wl_shm", 4, 1),
        ("xdg_wm_base", 5, 6),
        ("wp_alpha_modifier_v1", 11, 1),
        ("xdg_toplevel_tag_manager_v1", 12, 1),
        ("xdg_system_bell_v1", 13, 1),
    ] {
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
    let mut next_callback = 100;
    let mut roundtrip = |client: &mut Connection| {
        next_callback += 1;
        client
            .send(1, 0, Arguments::new().new_id(next_callback))
            .unwrap();
        while client.receive().unwrap().sender_id != next_callback {}
    };
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    client
        .send(5, 2, Arguments::new().new_id(7).object(6))
        .unwrap();
    client.send(7, 1, Arguments::new().new_id(8)).unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    let mut serial = None;
    while serial.is_none() {
        let message = client.receive().unwrap();
        if message.sender_id == 7 {
            serial = Some(Reader::new(&message.body).uint().unwrap());
        }
    }
    client
        .send(7, 4, Arguments::new().uint(serial.unwrap()))
        .unwrap();
    let mut file = memfd().unwrap();
    file.write_all(&[0xff; 16]).unwrap();
    client
        .send_fd(4, 0, Arguments::new().new_id(9).int(16), file.as_fd())
        .unwrap();
    client
        .send(
            9,
            0,
            Arguments::new()
                .new_id(10)
                .int(0)
                .int(2)
                .int(2)
                .int(8)
                .uint(1),
        )
        .unwrap();
    client
        .send(6, 1, Arguments::new().object(10).int(0).int(0))
        .unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    roundtrip(&mut client);
    let alpha = || server.surfaces.locked()[0].alpha_multiplier;
    assert_eq!(alpha(), u32::MAX);

    // The multiplier is double-buffered: it shows from the next commit.
    client
        .send(11, 1, Arguments::new().new_id(14).object(6))
        .unwrap();
    client
        .send(14, 1, Arguments::new().uint(u32::MAX / 2))
        .unwrap();
    roundtrip(&mut client);
    assert_eq!(alpha(), u32::MAX);
    client.send(6, 6, Arguments::new()).unwrap();
    roundtrip(&mut client);
    assert_eq!(alpha(), u32::MAX / 2);
    // Destroying the object makes the surface opaque again on commit,
    // and frees the surface for a new one.
    client.send(14, 0, Arguments::new()).unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    client
        .send(11, 1, Arguments::new().new_id(15).object(6))
        .unwrap();
    roundtrip(&mut client);
    assert_eq!(alpha(), u32::MAX);

    // Tags and descriptions are accepted for an xdg_toplevel.
    client
        .send(12, 1, Arguments::new().object(8).string("main"))
        .unwrap();
    client
        .send(12, 2, Arguments::new().object(8).string("Main window"))
        .unwrap();

    // Rings reach the shell as one pending bell, the latest winning.
    client.send(13, 1, Arguments::new().object(0)).unwrap();
    client.send(13, 1, Arguments::new().object(6)).unwrap();
    roundtrip(&mut client);
    assert_eq!(server.input.locked().system_bell, Some((34, 6)));
    // Only with the visual bell on do they also flash the screen, once.
    assert!(!server.take_bell_flash());
    server.set_visual_bell(true);
    client.send(13, 1, Arguments::new().object(6)).unwrap();
    roundtrip(&mut client);
    assert!(server.take_bell_flash());
    assert!(!server.take_bell_flash());

    // A second modifier for the same surface is a protocol error.
    client
        .send(11, 1, Arguments::new().new_id(16).object(6))
        .unwrap();
    assert!(thread.join().unwrap().is_err());
}

/// Every configure carries the whole window state. A resize sent before the
/// client has drawn at its new size (here from `set_min_size`) must repeat
/// the fullscreen or maximized state, or Chromium leaves video fullscreen.
#[test]
fn resize_configures_keep_the_fullscreen_and_maximized_states() {
    const MAXIMIZED: u32 = 1;
    const FULLSCREEN: u32 = 2;
    for mode in [LayoutMode::Floating, LayoutMode::Tiling] {
        let server = test_server(Vec::new());
        server.set_layout_mode(mode);
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 34, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [
            ("wl_compositor", 3, 4),
            ("wl_shm", 4, 1),
            ("xdg_wm_base", 5, 6),
        ] {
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
        // Collects the toplevel's configures up to a sync: size and states.
        let mut next_callback = 100;
        let mut configures = |client: &mut Connection| {
            next_callback += 1;
            client
                .send(1, 0, Arguments::new().new_id(next_callback))
                .unwrap();
            let mut seen = Vec::new();
            loop {
                let message = client.receive().unwrap();
                if message.sender_id == next_callback {
                    return seen;
                }
                if message.sender_id == 7 {
                    let serial = Reader::new(&message.body).uint().unwrap();
                    client.send(7, 4, Arguments::new().uint(serial)).unwrap();
                }
                if (message.sender_id, message.opcode) == (8, 0) {
                    let mut reader = Reader::new(&message.body);
                    let size = (reader.int().unwrap(), reader.int().unwrap());
                    let states: Vec<u32> = reader
                        .array()
                        .unwrap()
                        .chunks_exact(4)
                        .map(|state| u32::from_ne_bytes(state.try_into().unwrap()))
                        .collect();
                    seen.push((size, states));
                }
            }
        };
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        client
            .send(5, 2, Arguments::new().new_id(7).object(6))
            .unwrap();
        client.send(7, 1, Arguments::new().new_id(8)).unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        configures(&mut client);
        let mut file = memfd().unwrap();
        file.write_all(&[0xff; 16]).unwrap();
        client
            .send_fd(4, 0, Arguments::new().new_id(9).int(16), file.as_fd())
            .unwrap();
        client
            .send(
                9,
                0,
                Arguments::new()
                    .new_id(10)
                    .int(0)
                    .int(2)
                    .int(2)
                    .int(8)
                    .uint(1),
            )
            .unwrap();
        client
            .send(6, 1, Arguments::new().object(10).int(0).int(0))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        configures(&mut client);

        // set_fullscreen, then a new minimum size before the next frame.
        client.send(8, 11, Arguments::new().object(0)).unwrap();
        client.send(8, 8, Arguments::new().int(50).int(50)).unwrap();
        let mut seen = configures(&mut client);
        seen.extend(configures(&mut client));
        assert!(seen.len() >= 2, "{mode:?}: no resize followed: {seen:?}");
        for (size, states) in &seen {
            assert_eq!(*size, (800, 600), "{mode:?}");
            assert!(states.contains(&FULLSCREEN), "{mode:?}: {states:?}");
        }
        // Leaving fullscreen drops the state.
        client.send(8, 12, Arguments::new()).unwrap();
        client.send(8, 8, Arguments::new().int(60).int(60)).unwrap();
        let mut seen = configures(&mut client);
        seen.extend(configures(&mut client));
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|(_, states)| !states.contains(&FULLSCREEN)));

        if mode == LayoutMode::Floating {
            client.send(8, 9, Arguments::new()).unwrap();
            client.send(8, 8, Arguments::new().int(70).int(70)).unwrap();
            let mut seen = configures(&mut client);
            seen.extend(configures(&mut client));
            assert!(seen.len() >= 2, "no resize followed: {seen:?}");
            for (size, states) in &seen {
                assert_eq!(*size, seen[0].0);
                assert!(states.contains(&MAXIMIZED), "{states:?}");
            }
        } else {
            // A tiled window keeps its tile: maximizing is remembered for
            // floating mode, never shown here.
            const TILED_LEFT: u32 = 5;
            let tile = seen.last().unwrap().0;
            client.send(8, 9, Arguments::new()).unwrap();
            client.send(8, 8, Arguments::new().int(70).int(70)).unwrap();
            let mut seen = configures(&mut client);
            seen.extend(configures(&mut client));
            assert!(!seen.is_empty());
            for (size, states) in &seen {
                assert_eq!(*size, tile);
                assert!(!states.contains(&MAXIMIZED), "{states:?}");
                assert!(states.contains(&TILED_LEFT), "{states:?}");
            }
        }
        drop(client);
        let _ = thread.join().unwrap();
    }
}

#[test]
fn destroyed_roles_unmap_and_cursor_surfaces_stay_hidden() {
    let server = test_server(Vec::new());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 33, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        globals.insert(reader.string().unwrap().to_owned(), name);
    }
    for (interface, id, version) in [
        ("wl_compositor", 3, 4),
        ("wl_shm", 4, 1),
        ("xdg_wm_base", 5, 6),
        ("wl_seat", 20, 7),
    ] {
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
    // Everything the server sent so far, up to a sync callback.
    let mut next_callback = 100;
    let mut round_trip = |client: &mut Connection| -> Vec<Message> {
        next_callback += 1;
        client
            .send(1, 0, Arguments::new().new_id(next_callback))
            .unwrap();
        let mut seen = Vec::new();
        loop {
            let message = client.receive().unwrap();
            if message.sender_id == next_callback {
                return seen;
            }
            seen.push(message);
        }
    };
    let mut file = memfd().unwrap();
    file.write_all(&[0xffu8; 64]).unwrap();
    client
        .send_fd(4, 0, Arguments::new().new_id(9).int(64), file.as_fd())
        .unwrap();
    let buffer = |client: &mut Connection, id: u32| {
        client
            .send(
                9,
                0,
                Arguments::new()
                    .new_id(id)
                    .int(0)
                    .int(4)
                    .int(4)
                    .int(16)
                    .uint(0),
            )
            .unwrap();
    };
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    client
        .send(5, 2, Arguments::new().new_id(7).object(6))
        .unwrap();
    client.send(7, 1, Arguments::new().new_id(8)).unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    let serial = round_trip(&mut client)
        .iter()
        .find(|message| message.sender_id == 7)
        .map(|message| Reader::new(&message.body).uint().unwrap())
        .unwrap();
    client.send(7, 4, Arguments::new().uint(serial)).unwrap();
    buffer(&mut client, 10);
    client
        .send(6, 1, Arguments::new().object(10).int(0).int(0))
        .unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    round_trip(&mut client);
    assert_eq!(server.surfaces.locked().len(), 1);
    // Destroying the role objects unmaps the window, and the wl_surface
    // may be committed afterwards.
    client.send(8, 0, Arguments::new()).unwrap();
    client.send(7, 0, Arguments::new()).unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    round_trip(&mut client);
    assert!(server.surfaces.locked().is_empty());
    // A pointer image is handed back, never shown.
    client.send(20, 0, Arguments::new().new_id(21)).unwrap();
    client.send(3, 0, Arguments::new().new_id(22)).unwrap();
    client
        .send(21, 0, Arguments::new().uint(0).object(22).int(0).int(0))
        .unwrap();
    buffer(&mut client, 23);
    client
        .send(22, 1, Arguments::new().object(23).int(0).int(0))
        .unwrap();
    client.send(22, 6, Arguments::new()).unwrap();
    let events = round_trip(&mut client);
    assert!(
        events
            .iter()
            .any(|event| event.sender_id == 23 && event.opcode == 0)
    );
    assert!(server.surfaces.locked().is_empty());
    drop(client);
    let _ = thread.join();
}

#[test]
fn decoration_mode_follows_the_client() {
    let server = test_server(Vec::new());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 34, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        globals.insert(reader.string().unwrap().to_owned(), name);
    }
    for (interface, id, version) in [
        ("wl_compositor", 3, 4),
        ("wl_shm", 4, 1),
        ("xdg_wm_base", 5, 6),
        ("zxdg_decoration_manager_v1", 6, 1),
    ] {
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
    let mut file = memfd().unwrap();
    file.write_all(&[0xffu8; 64]).unwrap();
    client
        .send_fd(4, 0, Arguments::new().new_id(7).int(64), file.as_fd())
        .unwrap();
    // Three windows: client-side, server-side, and no decoration object.
    let mut decoration_replies = Vec::new();
    for (index, mode) in [Some(1u32), Some(2), None].into_iter().enumerate() {
        let base = 100 + index as u32 * 10;
        let (surface, xdg, toplevel, decoration, buffer) =
            (base, base + 1, base + 2, base + 3, base + 4);
        client.send(3, 0, Arguments::new().new_id(surface)).unwrap();
        client
            .send(5, 2, Arguments::new().new_id(xdg).object(surface))
            .unwrap();
        client
            .send(xdg, 1, Arguments::new().new_id(toplevel))
            .unwrap();
        if let Some(mode) = mode {
            client
                .send(6, 1, Arguments::new().new_id(decoration).object(toplevel))
                .unwrap();
            client
                .send(decoration, 1, Arguments::new().uint(mode))
                .unwrap();
        }
        client.send(surface, 6, Arguments::new()).unwrap();
        client
            .send(
                7,
                0,
                Arguments::new()
                    .new_id(buffer)
                    .int(0)
                    .int(4)
                    .int(4)
                    .int(16)
                    .uint(0),
            )
            .unwrap();
        client
            .send(surface, 1, Arguments::new().object(buffer).int(0).int(0))
            .unwrap();
        client.send(surface, 6, Arguments::new()).unwrap();
        client
            .send(1, 0, Arguments::new().new_id(90 + index as u32))
            .unwrap();
        loop {
            let message = client.receive().unwrap();
            if message.sender_id == 90 + index as u32 {
                break;
            }
            if message.sender_id == decoration && mode.is_some() {
                decoration_replies.push(Reader::new(&message.body).uint().unwrap());
            }
        }
    }
    // Crystal states its preference, then confirms what each client chose.
    assert_eq!(decoration_replies, [2, 1, 2, 2]);
    let surfaces = server.surfaces.locked();
    let decorated = |id: u32| {
        surfaces
            .iter()
            .find(|s| s.surface_id == id)
            .map(|s| s.client_decorated)
    };
    assert_eq!(decorated(100), Some(true));
    assert_eq!(decorated(110), Some(false));
    assert_eq!(decorated(120), Some(true));
    drop(surfaces);
    drop(client);
    let _ = thread.join();
}

fn capture_test_shared(input: Arc<Mutex<InputHub>>) -> ClientShared {
    ClientShared {
        bell: Arc::default(),
        surfaces: Arc::default(),
        presentation: Arc::new(AtomicU64::new(0)),
        keymap: Arc::new(Mutex::new(None)),
        output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input,
        clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
        theme: Arc::default(),
        gpu: GpuShared::default(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
    }
}

/// Lists the globals on `client` (registry 2, sync 3) and binds `bind`
/// as object 4 if it is offered; returns whether it was.
fn bind_listed_global(client: &mut Connection, bind: &str, version: u32) -> bool {
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    client.send(1, 0, Arguments::new().new_id(3)).unwrap();
    let mut found = false;
    loop {
        let message = client.receive().unwrap();
        if message.sender_id == 3 {
            return found;
        }
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        if reader.string().unwrap() == bind {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(name)
                        .string(bind)
                        .uint(version)
                        .new_id(4),
                )
                .unwrap();
            found = true;
        }
    }
}

#[test]
fn capture_globals_restrict_ordinary_clients_and_allow_compositor_connections() {
    // Ordinary clients never see `crystal_capture_v1` and cannot bind it.
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = capture_test_shared(Arc::new(Mutex::new(InputHub::default())));
    let thread = std::thread::spawn(move || serve_client(server_stream, 9, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    assert!(!bind_listed_global(
        &mut client,
        "crystal_capture_v1",
        capture_wire::VERSION
    ));
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(GLOBAL_CRYSTAL_CAPTURE)
                .string("crystal_capture_v1")
                .uint(capture_wire::VERSION)
                .new_id(4),
        )
        .unwrap();
    assert!(thread.join().unwrap().is_err());

    // Any client may only ask for a capture launch (and unknown modes disconnect).
    let input = Arc::new(Mutex::new(InputHub::default()));
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = capture_test_shared(Arc::clone(&input));
    let thread = std::thread::spawn(move || serve_client(server_stream, 9, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    assert!(bind_listed_global(
        &mut client,
        "crystal_capture_launcher_v1",
        capture_wire::LAUNCHER_VERSION
    ));
    client
        .send(
            4,
            capture_wire::LAUNCHER_REQ_LAUNCH,
            Arguments::new().uint(CaptureLaunch::Portal.wire()),
        )
        .unwrap();
    client.send(1, 0, Arguments::new().new_id(5)).unwrap();
    while client.receive().unwrap().sender_id != 5 {}
    assert_eq!(
        std::mem::take(&mut input.lock().unwrap().capture_launches),
        [false, false, true]
    );
    client
        .send(
            4,
            capture_wire::LAUNCHER_REQ_LAUNCH,
            Arguments::new().uint(7),
        )
        .unwrap();
    assert!(thread.join().unwrap().is_err());

    // Compositor-made capture connections see `crystal_capture_v1` and can pass in more.
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = capture_test_shared(input);
    let thread = std::thread::spawn(move || {
        serve_client(
            server_stream,
            super::crystal_capture::CAPTURE_ID_BASE + 1_000_000,
            false,
            shared,
        )
    });
    let mut root = Connection::from_stream(client_stream).unwrap();
    assert!(bind_listed_global(
        &mut root,
        "crystal_capture_v1",
        capture_wire::VERSION
    ));
    let (ours, theirs) = UnixStream::pair().unwrap();
    root.send_fd(
        4,
        capture_wire::REQ_CONNECT,
        Arguments::new(),
        theirs.as_fd(),
    )
    .unwrap();
    drop(theirs);
    let mut passed = Connection::from_stream(ours).unwrap();
    assert!(
        bind_listed_global(&mut passed, "crystal_capture_v1", capture_wire::VERSION),
        "a passed-in connection is a capture connection too"
    );
    drop(passed);
    drop(root);
    let _ = thread.join();
}

#[test]
fn protocol_xml_matches_server_opcode_tables() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
    for (file, expected_name, expected_version, expected_reqs, expected_evts) in [
        (
            "crystal_a11y_v1.xml",
            "crystal_a11y_provider_v1",
            a11y::wire::PROVIDER_VERSION,
            a11y::wire::PROVIDER_REQUESTS,
            a11y::wire::PROVIDER_EVENTS,
        ),
        (
            "crystal_a11y_v1.xml",
            "crystal_a11y_consumer_v1",
            a11y::wire::CONSUMER_VERSION,
            a11y::wire::CONSUMER_REQUESTS,
            a11y::wire::CONSUMER_EVENTS,
        ),
        (
            "crystal_a11y_v1.xml",
            "crystal_agent_launcher_v1",
            a11y::wire::LAUNCHER_VERSION,
            a11y::wire::LAUNCHER_REQUESTS,
            a11y::wire::LAUNCHER_EVENTS,
        ),
        (
            "crystal_a11y_v1.xml",
            "crystal_a11y_bridge_v1",
            a11y::wire::BRIDGE_VERSION,
            a11y::wire::BRIDGE_REQUESTS,
            a11y::wire::BRIDGE_EVENTS,
        ),
        (
            "crystal_capture_v1.xml",
            "crystal_capture_v1",
            capture_wire::VERSION,
            capture_wire::REQUESTS,
            capture_wire::EVENTS,
        ),
        (
            "crystal_capture_v1.xml",
            "crystal_capture_launcher_v1",
            capture_wire::LAUNCHER_VERSION,
            capture_wire::LAUNCHER_REQUESTS,
            capture_wire::LAUNCHER_EVENTS,
        ),
    ] {
        let xml = std::fs::read_to_string(root.join(file)).unwrap();
        let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
        let iface = interfaces
            .iter()
            .find(|iface| iface.name == expected_name)
            .unwrap_or_else(|| panic!("{file} lacks {expected_name}"));
        assert_eq!(iface.version, expected_version);
        let reqs = iface
            .requests
            .iter()
            .enumerate()
            .map(|(i, m)| (i as u16, m.name.as_str()))
            .collect::<Vec<_>>();
        let evts = iface
            .events
            .iter()
            .enumerate()
            .map(|(i, m)| (i as u16, m.name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(reqs, expected_reqs, "{file} requests");
        assert_eq!(evts, expected_evts, "{file} events");
    }
}

#[test]
fn crystal_theme_sends_on_bind_and_on_change_only() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let server_bell = Arc::clone(&bell);
    let server_theme = Arc::clone(&theme);
    let thread = std::thread::spawn(move || {
        serve_client(
            server_stream,
            19,
            false,
            ClientShared {
                bell: server_bell,
                surfaces: Arc::default(),
                presentation: Arc::new(AtomicU64::new(0)),
                keymap: Arc::new(Mutex::new(None)),
                output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                input: Arc::new(Mutex::new(InputHub::default())),
                clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                theme: server_theme,
                gpu: GpuShared::default(),
                a11y: Arc::default(),
                sandbox: Arc::default(),
                pending_clients: Arc::default(),
            },
        )
    });
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let msg = client.receive().unwrap();
        let mut r = Reader::new(&msg.body);
        let id = r.uint().unwrap();
        let iface = r.string().unwrap().to_owned();
        globals.insert(iface, id);
    }
    let comp_id = globals["wl_compositor"];
    let theme_id = globals["crystal_theme_v1"];
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(comp_id)
                .string("wl_compositor")
                .uint(4)
                .new_id(3),
        )
        .unwrap();
    client.send(3, 0, Arguments::new().new_id(4)).unwrap();
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(theme_id)
                .string("crystal_theme_v1")
                .uint(protocol::CRYSTAL_THEME_VERSION)
                .new_id(5),
        )
        .unwrap();
    client.send(1, 0, Arguments::new().new_id(6)).unwrap();

    let initial = client.receive().unwrap();
    assert_eq!(
        (initial.sender_id, initial.opcode),
        (5, protocol::THEME_EVT_LAYOUT)
    );
    assert_eq!(
        Reader::new(&initial.body).uint().unwrap(),
        protocol::LAYOUT_DESKTOP
    );
    let initial_tokens = client.receive().unwrap();
    assert_eq!(
        (initial_tokens.sender_id, initial_tokens.opcode),
        (5, protocol::THEME_EVT_TOKENS)
    );
    let mut r = Reader::new(&initial_tokens.body);
    assert_eq!(r.uint().unwrap(), 0); // Bright
    assert_eq!(client.receive().unwrap().sender_id, 6);
    assert_eq!(client.receive().unwrap().sender_id, 1);

    // No change -> sync returns immediately without any tokens event.
    bell.ring_clients();
    client.send(1, 0, Arguments::new().new_id(7)).unwrap();
    assert_eq!(client.receive().unwrap().sender_id, 7);
    assert_eq!(client.receive().unwrap().sender_id, 1);

    // Change global theme to Dim with custom accent and compact layout -> layout + tokens events.
    let dim = ThemeWire::from_tokens(&Tokens::derive(0.12, None, Some(0x7b_5cff), false));
    {
        let mut guard = theme.locked();
        guard.global = dim;
        guard.compact = true;
        guard.surfaces.insert((19, 4), dim);
        guard.surfaces.insert((999, 4), dim);
    }
    bell.ring_clients();
    client.send(1, 0, Arguments::new().new_id(8)).unwrap();
    let ev_layout = client.receive().unwrap();
    assert_eq!(
        (ev_layout.sender_id, ev_layout.opcode),
        (5, protocol::THEME_EVT_LAYOUT)
    );
    assert_eq!(
        Reader::new(&ev_layout.body).uint().unwrap(),
        protocol::LAYOUT_COMPACT
    );
    let ev1 = client.receive().unwrap();
    assert_eq!((ev1.sender_id, ev1.opcode), (5, protocol::THEME_EVT_TOKENS));
    let mut r1 = Reader::new(&ev1.body);
    assert_eq!(r1.uint().unwrap(), dim.side);
    assert_eq!(r1.uint().unwrap(), dim.k);
    assert_eq!(r1.uint().unwrap(), dim.luma);
    assert_eq!(r1.uint().unwrap(), dim.accent);
    assert_eq!(r1.uint().unwrap(), dim.flags);

    let ev2 = client.receive().unwrap();
    assert_eq!(
        (ev2.sender_id, ev2.opcode),
        (5, protocol::THEME_EVT_SURFACE_TOKENS)
    );
    let mut r2 = Reader::new(&ev2.body);
    assert_eq!(r2.uint().unwrap(), 4);
    assert_eq!(r2.uint().unwrap(), dim.side);
    assert_eq!(client.receive().unwrap().sender_id, 8);
    assert_eq!(client.receive().unwrap().sender_id, 1);

    drop(client);
    let _ = thread.join();
}

#[test]
fn crystal_glass_sets_and_validates_regions() {
    use crystal_renderer::{GlassKind, GlassRegion};

    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let server_surfaces = Arc::clone(&surfaces);
    let thread = std::thread::spawn(move || {
        serve_client(
            server_stream,
            21,
            false,
            ClientShared {
                bell: Arc::default(),
                surfaces: server_surfaces,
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
        )
    });
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let msg = client.receive().unwrap();
        let mut r = Reader::new(&msg.body);
        let id = r.uint().unwrap();
        let iface = r.string().unwrap().to_owned();
        globals.insert(iface, id);
    }
    for (iface, id, ver) in [
        ("wl_compositor", 3, 4),
        ("wl_shm", 4, 1),
        ("crystal_glass_v1", 5, 1),
    ] {
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(globals[iface])
                    .string(iface)
                    .uint(ver)
                    .new_id(id),
            )
            .unwrap();
    }
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    let regions = vec![GlassRegion {
        rect: Rect {
            x: 0,
            y: 0,
            width: 220,
            height: 400,
        },
        radius: 12,
        kind: GlassKind::Sidebar,
    }];
    let encoded = GlassRegion::encode_slice(&regions);
    client
        .send(
            5,
            protocol::GLASS_REQ_SET_REGIONS,
            Arguments::new().object(6).array(&encoded),
        )
        .unwrap();
    let mut file = memfd().unwrap();
    file.write_all(&[0xffu8; 16]).unwrap();
    client
        .send_fd(4, 0, Arguments::new().new_id(7).int(16), file.as_fd())
        .unwrap();
    client
        .send(
            7,
            0,
            Arguments::new()
                .new_id(8)
                .int(0)
                .int(2)
                .int(2)
                .int(8)
                .uint(0),
        )
        .unwrap();
    client
        .send(6, 1, Arguments::new().object(8).int(0).int(0))
        .unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    client.send(1, 0, Arguments::new().new_id(9)).unwrap();
    // wl_shm's two format events, then the buffer release.
    for _ in 0..3 {
        let _ = client.receive().unwrap();
    }
    assert_eq!(client.receive().unwrap().sender_id, 9);
    assert_eq!(client.receive().unwrap().sender_id, 1);
    assert_eq!(&*surfaces.locked()[0].glass_regions, &regions[..]);

    // Updating glass regions without attaching a new buffer commits immediately.
    let onyx = vec![GlassRegion {
        rect: Rect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        },
        radius: 12,
        kind: GlassKind::Onyx,
    }];
    let encoded_onyx = GlassRegion::encode_slice(&onyx);
    client
        .send(
            5,
            protocol::GLASS_REQ_SET_REGIONS,
            Arguments::new().object(6).array(&encoded_onyx),
        )
        .unwrap();
    client.send(6, 6, Arguments::new()).unwrap();
    client.send(1, 0, Arguments::new().new_id(10)).unwrap();
    assert_eq!(client.receive().unwrap().sender_id, 10);
    assert_eq!(client.receive().unwrap().sender_id, 1);
    assert_eq!(&*surfaces.locked()[0].glass_regions, &onyx[..]);

    // Malformed region array triggers a protocol error and tears down cleanly.
    client
        .send(
            5,
            protocol::GLASS_REQ_SET_REGIONS,
            Arguments::new().object(6).array(&[1, 2, 3]),
        )
        .unwrap();
    let res = thread.join().unwrap();
    assert!(res.is_err());
}

#[test]
fn crystal_scroll_moves_the_last_commit() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let server_surfaces = Arc::clone(&surfaces);
    let thread = std::thread::spawn(move || {
        serve_client(
            server_stream,
            22,
            false,
            ClientShared {
                bell: Arc::default(),
                surfaces: server_surfaces,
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
        )
    });
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let msg = client.receive().unwrap();
        let mut r = Reader::new(&msg.body);
        let id = r.uint().unwrap();
        globals.insert(r.string().unwrap().to_owned(), id);
    }
    for (iface, id, version) in [
        ("wl_compositor", 3, 4),
        ("wl_shm", 4, 1),
        ("crystal_scroll_v1", 5, protocol::CRYSTAL_SCROLL_VERSION),
    ] {
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(globals[iface])
                    .string(iface)
                    .uint(version)
                    .new_id(id),
            )
            .unwrap();
    }
    client.send(3, 0, Arguments::new().new_id(6)).unwrap();
    let file = memfd().unwrap();
    // Four rows of four pixels, each row one value.
    let write = |rows: [u32; 4]| {
        let bytes: Vec<u8> = rows
            .iter()
            .flat_map(|row| [row.to_ne_bytes(); 4])
            .flatten()
            .collect();
        crystal_sys::fs::FileExt::write_all_at(&file, &bytes, 0).unwrap();
    };
    write([1, 2, 3, 4]);
    client
        .send_fd(4, 0, Arguments::new().new_id(7).int(64), file.as_fd())
        .unwrap();
    let buffer = Arguments::new()
        .new_id(8)
        .int(0)
        .int(4)
        .int(4)
        .int(16)
        .uint(0);
    client.send(7, 0, buffer).unwrap();
    let mut sync = 9;
    let mut commit = |client: &mut Connection, attach: bool| {
        if attach {
            client
                .send(6, 1, Arguments::new().object(8).int(0).int(0))
                .unwrap();
            client
                .send(6, 9, Arguments::new().int(0).int(0).int(4).int(4))
                .unwrap();
        }
        client.send(6, 6, Arguments::new()).unwrap();
        client.send(1, 0, Arguments::new().new_id(sync)).unwrap();
        while client.receive().unwrap().sender_id != sync {}
        sync += 1;
        let surfaces = surfaces.locked();
        [0, 4, 8, 12].map(|start| {
            let row = &surfaces[0].pixels[start..start + 4];
            assert!(row.iter().all(|&pixel| pixel == row[0]));
            row[0]
        })
    };
    let scroll = |client: &mut Connection| {
        let row = |y, height| Rect {
            x: 0,
            y,
            width: 4,
            height,
        };
        let scrolled = crystal_renderer::ScrolledPixels {
            area: row(0, 4),
            by: (0, -1),
            changed: vec![row(3, 1)],
            packed: None,
        };
        client
            .send(
                5,
                protocol::SCROLL_REQ_SCROLLED,
                Arguments::new().object(6).array(&scrolled.encode()),
            )
            .unwrap();
    };
    assert_eq!(commit(&mut client, true), [1, 2, 3, 4]);
    // Only the changed row is read: the others say where they came from.
    write([91, 92, 93, 94]);
    scroll(&mut client);
    assert_eq!(commit(&mut client, true), [2, 3, 4, 94]);
    // It was true of that commit only.
    assert_eq!(commit(&mut client, true), [91, 92, 93, 94]);
    write([5, 6, 7, 8]);
    scroll(&mut client);
    assert_eq!(commit(&mut client, false), [91, 92, 93, 94]);
    assert_eq!(commit(&mut client, true), [5, 6, 7, 8]);

    client
        .send(
            5,
            protocol::SCROLL_REQ_SCROLLED,
            Arguments::new().object(6).array(&[1, 2, 3]),
        )
        .unwrap();
    assert!(thread.join().unwrap().is_err());
}

#[test]
fn alt_tab_and_the_overview_switch_windows() {
    let window = |client: u64, title: &str, app_id: &str, x: i32| SurfaceSnapshot {
        client_id: client,
        surface_id: 1,
        width: 380,
        height: 240,
        buffer_size: (380, 240),
        pixels: vec![0xff00_0000; 380 * 240].into(),
        title: title.into(),
        app_id: app_id.into(),
        maximized: false,
        fullscreen: false,
        tiled: false,
        floating: true,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x,
        y: 41,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    };
    let server = test_server(vec![
        window(1, "Alpha", "crystal.onyx", 11),
        window(2, "Beta", "crystal.lattice", 406),
    ]);
    server.set_animations_enabled(false);
    let key = |key: u32, pressed: bool| server.forward_input(InputEvent::Key { key, pressed });
    assert!(server.window_action(1, 1, WindowAction::Activate));
    assert!(server.window_action(2, 1, WindowAction::Activate));
    assert_eq!(server.debug_state().focused_window, "Beta");

    // A quick Alt+Tab flips to the previous window without showing
    // the switcher. Time is given explicitly: `pressed` comes before the
    // switcher opened, so the row is not due, however slow the machine.
    let pressed = Instant::now();
    key(56, true);
    key(15, true);
    assert_eq!(server.debug_state().focused_window, "none");
    assert!(server.switcher_scene_at(pressed).is_none());
    assert!(!server.tick_animations(pressed));
    assert!(server.wake_timeout(pressed).is_some());
    key(15, false);
    key(56, false);
    assert_eq!(server.debug_state().focused_window, "Alpha");
    assert!(server.switcher_scene().is_none());

    // Held, the row shows both windows; Esc keeps the window in front.
    key(56, true);
    key(15, true);
    let held = Instant::now() + views::ALT_TAB_DELAY;
    assert!(server.tick_animations(held));
    let scene = server.switcher_scene_at(held).unwrap();
    assert_eq!(scene.cards.len(), 2);
    assert_eq!(scene.texts[0].text, "Beta");
    key(1, true);
    key(56, false);
    assert_eq!(server.debug_state().focused_window, "Alpha");

    // Super+Tab opens the overview with the workspace's windows.
    key(125, true);
    key(15, true);
    key(15, false);
    key(125, false);
    assert!(server.overview_open());
    assert_eq!(server.switcher_scene().unwrap().cards.len(), 2);
    // Esc with an empty search closes it and gives Alpha the keyboard.
    key(1, true);
    assert!(!server.overview_open());
    assert_eq!(server.debug_state().focused_window, "Alpha");
    server.open_overview();
    assert!(server.overview_open());
    // A tap on Super closes it too.
    key(125, true);
    key(125, false);
    assert!(!server.overview_open());
}

#[test]
fn tiling_and_floating_shortcuts_swap_snap_workspaces_and_menus() {
    let win1 = SurfaceSnapshot {
        client_id: 1,
        surface_id: 10,
        width: 380,
        height: 240,
        buffer_size: (380, 240),
        pixels: vec![0; 380 * 240].into(),
        title: "Alpha".into(),
        app_id: "crystal.onyx".into(),
        maximized: false,
        fullscreen: false,
        tiled: true,
        floating: false,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 11,
        y: 41,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    };
    let win2 = SurfaceSnapshot {
        client_id: 2,
        surface_id: 20,
        width: 380,
        height: 240,
        buffer_size: (380, 240),
        pixels: vec![0; 380 * 240].into(),
        title: "Beta".into(),
        app_id: "crystal.lattice".into(),
        maximized: false,
        fullscreen: false,
        tiled: true,
        floating: false,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 406,
        y: 41,
        workspace: 0,
        minimized: false,
        kind: SurfaceKind::Application,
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
    };
    let server = test_server(vec![win1, win2]);
    server.set_animations_enabled(false);
    assert_eq!(server.layout_mode(), LayoutMode::Tiling);

    // Trigger initial tiling relayout via Super+J (key 36) twice, using Right Alt (100) as Super.
    server.forward_input(InputEvent::Key {
        key: 100,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 36,
        pressed: true,
    });
    // First Super+J flips split to vertical (top / bottom).
    let vertical = server.surfaces();
    assert_eq!(vertical.len(), 2);
    assert_eq!(vertical[0].x, vertical[1].x);
    assert!(vertical[0].y < vertical[1].y);

    // Second Super+J flips split back to horizontal (left / right).
    server.forward_input(InputEvent::Key {
        key: 36,
        pressed: true,
    });
    let horiz = server.surfaces();
    assert!(horiz[0].x < horiz[1].x);
    assert_eq!(horiz[0].y, horiz[1].y);

    // Super+Right (106) moves focus from win1 (left) to win2 (right).
    server.forward_input(InputEvent::Key {
        key: 106,
        pressed: true,
    });
    assert_eq!(server.debug_state().focused_window, "Beta");

    // Super+Shift+Left (42 + 105) swaps win2 left with win1.
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 105,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: false,
    });
    let swapped = server.surfaces();
    let beta = swapped.iter().find(|s| s.client_id == 2).unwrap();
    let alpha = swapped.iter().find(|s| s.client_id == 1).unwrap();
    assert!(beta.x < alpha.x);

    // Super+V (47) opens the Windows 11-style Clipboard History panel.
    server.forward_input(InputEvent::Key {
        key: 47,
        pressed: true,
    });
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLIPBOARD));
    server.forward_input(InputEvent::Key {
        key: 47,
        pressed: true,
    });
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));

    // Super+Shift+T (42, 20) gives the taskbar the keyboard, and again
    // takes it back.
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: true,
    });
    for expected in [protocol::PANEL_TASKBAR, protocol::PANEL_CLOSE] {
        server.forward_input(InputEvent::Key {
            key: 20,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 20,
            pressed: false,
        });
        assert_eq!(server.take_panel_request(), Some(expected));
    }
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: false,
    });

    // Super+A (30), Super+N (49) queue panel requests; Super+Tab (15) opens and closes the overview on desktop; Esc (1) closes open panel.
    server.forward_input(InputEvent::Key {
        key: 30,
        pressed: true,
    });
    assert_eq!(
        server.take_panel_request(),
        Some(protocol::PANEL_QUICK_SETTINGS)
    );
    server.forward_input(InputEvent::Key {
        key: 49,
        pressed: true,
    });
    assert_eq!(
        server.take_panel_request(),
        Some(protocol::PANEL_NOTIFICATION_CENTRE)
    );
    server.forward_input(InputEvent::Key {
        key: 15,
        pressed: true,
    });
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_SWITCHER));
    assert!(server.overview_open());
    server.forward_input(InputEvent::Key {
        key: 15,
        pressed: true,
    });
    assert!(!server.overview_open());
    server.forward_input(InputEvent::Key {
        key: 49,
        pressed: true,
    });
    assert_eq!(
        server.take_panel_request(),
        Some(protocol::PANEL_NOTIFICATION_CENTRE)
    );
    server.forward_input(InputEvent::Key {
        key: 100,
        pressed: false,
    });
    server.forward_input(InputEvent::Key {
        key: 1,
        pressed: true,
    });
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));

    // Super+Shift+Space (125 + 42 + 57) switches global layout to Floating.
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 57,
        pressed: true,
    });
    assert_eq!(server.layout_mode(), LayoutMode::Floating);
    assert_eq!(
        server.osd_pill(),
        Some((OsdKind::Floating, "Floating windows".into()))
    );

    // Super+Shift+9 (key 10) moves focused window (win2) to workspace 9 (index 8).
    server.forward_input(InputEvent::Key {
        key: 10,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: false,
    });
    assert_eq!(server.workspace_occupancy(), (1 << 0) | (1 << 8));

    // Super+9 (key 10) switches to workspace 9 (index 8).
    server.forward_input(InputEvent::Key {
        key: 10,
        pressed: true,
    });
    assert_eq!(server.debug_state().workspace, 8);
    assert_eq!(server.surfaces().len(), 1);
    assert_eq!(server.surfaces()[0].client_id, 2);

    // Super+Scroll steps back to workspace 8 (index 7), then Super+1 (key 2) returns to workspace 1 (index 0).
    server.forward_input(InputEvent::PointerAxis {
        axis: 0,
        value: -10.0,
        source: crate::desktop::ScrollSource::Wheel,
        v120: -120,
        inverted: false,
    });
    assert_eq!(server.debug_state().workspace, 7);
    server.forward_input(InputEvent::Key {
        key: 2,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: false,
    });
    assert_eq!(server.debug_state().workspace, 0);

    // Right-click on win1's title bar requests a window menu from the shell.
    let w1 = &server.surfaces()[0];
    let title_x = w1.x + 60;
    let title_y = w1.y - 15;
    server.forward_input(InputEvent::PointerMotion {
        x: f64::from(title_x),
        y: f64::from(title_y),
    });
    server.forward_input(InputEvent::PointerButton {
        button: 0x111,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerButton {
        button: 0x111,
        pressed: false,
    });
    assert_eq!(
        server.take_window_menu_request(),
        Some((1, 10, title_x, title_y))
    );
}

#[test]
fn phone_layout_gestures_switcher_and_desktop_restore() {
    let alpha = SurfaceSnapshot {
        client_id: 1,
        surface_id: 10,
        width: 500,
        height: 400,
        buffer_size: (500, 400),
        pixels: vec![0xff11_2233; 500 * 400].into(),
        title: "Onyx".into(),
        app_id: "crystal.onyx".into(),
        maximized: false,
        fullscreen: false,
        tiled: true,
        floating: false,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 11,
        y: 41,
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
    };
    let beta = SurfaceSnapshot {
        client_id: 2,
        surface_id: 10,
        width: 500,
        height: 400,
        buffer_size: (500, 400),
        pixels: vec![0xff44_5566; 500 * 400].into(),
        title: "Lattice".into(),
        app_id: "crystal.lattice".into(),
        maximized: false,
        fullscreen: false,
        tiled: true,
        floating: false,
        focused: true,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: 650,
        y: 41,
        workspace: 2,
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
    };
    let server = test_server(vec![alpha, beta]);
    server.set_output_size(1280, 720);
    server.set_animations_enabled(false);
    {
        let shared = server.surfaces.locked();
        let mut hub = server.input.locked();
        sync_surfaces_into_wm(&mut hub, &shared);
        hub.wm
            .set_workspace(2, (1280, 720), (0, 64), Instant::now());
        hub.active_workspace = 2;
        hub.wm.set_focused(Some((2, 10)));
        set_keyboard_focus(&mut hub, Some((2, 10)));
    }

    // Resize to phone width (390×844): enters phone mode, full-screen flat app.
    server.set_output_size(390, 844);
    assert!(server.is_phone());
    assert_eq!(server.new_window_size(), (390, 784));
    let phone_surfaces = server.surfaces();
    assert_eq!(phone_surfaces.len(), 1);
    assert_eq!(phone_surfaces[0].client_id, 2);
    assert!(phone_surfaces[0].flat);
    assert_eq!(
        (
            phone_surfaces[0].x,
            phone_surfaces[0].y,
            phone_surfaces[0].width,
            phone_surfaces[0].height
        ),
        (0, 36, 390, 784)
    );
    assert!(server.home_bar_visible());

    // Super+1, Super+V, Super+Shift+Space do nothing on phone.
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 2,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 47,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 57,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 42,
        pressed: false,
    });
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: false,
    });
    assert_eq!(server.layout_mode(), LayoutMode::Tiling);
    assert_eq!(server.debug_state().workspace, 2);
    assert_eq!(server.osd_pill(), None);

    // Home bar drag up scales the front app; short release goes home.
    server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 832.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 760.0 });
    let dragged = server.surfaces();
    assert_eq!(dragged.len(), 1);
    assert!(dragged[0].scaled);
    assert!(dragged[0].width < 390 && dragged[0].height < 784);
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    assert!(server.surfaces().is_empty());
    assert!(!server.home_bar_visible());

    // Super+Tab opens switcher, arrow moves, Enter activates Onyx (client 1).
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 15,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: false,
    });
    assert_eq!(server.take_panel_request(), Some(protocol::PANEL_SWITCHER));
    let scene = server.switcher_scene().unwrap();
    assert_eq!(scene.cards.len(), 2);
    assert_eq!(scene.cards[0].app_id, "crystal.lattice");
    assert_eq!(scene.cards[1].app_id, "crystal.onyx");

    // Super+Tab again returns without changing front app, then reopen via home bar tap.
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 15,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: false,
    });
    assert!(server.switcher_scene().is_none());

    // Open switcher again via Super+Tab, select second card (Right arrow), Enter opens Onyx.
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 15,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 125,
        pressed: false,
    });
    server.forward_input(InputEvent::Key {
        key: 106,
        pressed: true,
    });
    server.forward_input(InputEvent::Key {
        key: 28,
        pressed: true,
    });
    assert!(server.switcher_scene().is_none());
    assert_eq!(server.surfaces()[0].client_id, 1);
    assert!(server.home_bar_visible());

    // Sideways swipe on home bar switches to next app (Lattice).
    server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 832.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 110.0, y: 832.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    assert_eq!(server.surfaces()[0].client_id, 2);

    // Long swipe up opens switcher; Delete closes Lattice and drops to Onyx, second Delete goes home.
    server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 832.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: true,
    });
    server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 650.0 });
    server.forward_input(InputEvent::PointerButton {
        button: 0x110,
        pressed: false,
    });
    assert!(server.switcher_scene().is_some());
    server.forward_input(InputEvent::Key {
        key: 111,
        pressed: true,
    });
    assert_eq!(server.switcher_scene().unwrap().cards.len(), 1);
    server.forward_input(InputEvent::Key {
        key: 111,
        pressed: true,
    });
    assert!(server.switcher_scene().is_none());
    assert!(!server.home_bar_visible());

    // Resizing back to desktop (1280×720) restores workspace 2 and tiling mode.
    server.set_output_size(1280, 720);
    assert!(!server.is_phone());
    assert_eq!(server.debug_state().workspace, 2);
    assert_eq!(server.layout_mode(), LayoutMode::Tiling);
    let desktop_surfaces = server.surfaces();
    assert_eq!(desktop_surfaces.len(), 1);
    assert!(!desktop_surfaces[0].flat);
    assert!(desktop_surfaces[0].tiled);
}

#[test]
fn clipboard_history_handles_text_files_images_pins_caps_and_exit() {
    let mut hub = ClipboardHub::default();
    hub.devices.insert(1);
    let (label, data) = files_entry("file:///home/a/Report%20one.pdf\r\nfile:///b.txt\n").unwrap();
    assert_eq!(label.as_ref(), "Report one.pdf and 1 more");
    assert!(
        files_entry("https://example.org/\n").is_none(),
        "links stay text"
    );
    let id = hub.record(label, CLIP_FILES, Some(data)).unwrap();
    // Pasting it offers the URI list, served by the compositor.
    let entry = hub.history.iter().find(|e| e.id == id).unwrap().clone();
    hub.set_compositor_entry(&entry);
    let selection = hub.selection.clone().unwrap();
    assert_eq!(selection.mime_types[0], "text/uri-list");
    assert!(selection.compositor_bytes.is_some() && selection.compositor_text.is_none());

    let png = crystal_renderer::encode_png(300, 150, &vec![0xff00_ff00; 300 * 150]).unwrap();
    let (label, data) = image_entry(png).unwrap();
    assert_eq!(label.as_ref(), "Image · 300 × 150");
    let thumb = data.thumb.clone().unwrap();
    assert_eq!((thumb.0, thumb.1), (96, 48));
    for index in 0..6u8 {
        let mut data = data.clone();
        data.bytes = Arc::from(vec![index; 4]);
        hub.record(Arc::from("img"), CLIP_IMAGE, Some(data));
    }
    let images = hub.history.iter().filter(|e| e.kind == CLIP_IMAGE).count();
    assert_eq!(images, MAX_CLIPBOARD_IMAGES);
    assert!(hub.history.iter().any(|e| e.kind == CLIP_FILES));

    // Deduplication, pinning, capping, and surviving client exit.
    let mut hub = ClipboardHub::default();
    hub.devices.insert(1);
    hub.devices.insert(2);

    let id1 = hub.record_text("first".into()).unwrap();
    let id2 = hub.record_text("second".into()).unwrap();
    assert_ne!(id1, id2);
    assert_eq!(hub.history.len(), 2);
    assert_eq!(hub.history[0].text.as_ref(), "second");

    // Pin "first", then re-copy it: it moves to top and stays pinned.
    hub.history.iter_mut().find(|e| e.id == id1).unwrap().pinned = true;
    hub.record_text("first".into()).unwrap();
    assert_eq!(hub.history.len(), 2);
    assert_eq!(hub.history[0].text.as_ref(), "first");
    assert!(hub.history[0].pinned);

    // Cap at MAX_CLIPBOARD_HISTORY (25) while keeping pinned entry.
    for i in 0..30 {
        hub.record_text(format!("entry-{i}"));
    }
    assert_eq!(hub.history.len(), MAX_CLIPBOARD_HISTORY);
    assert!(
        hub.history
            .iter()
            .any(|e| e.text.as_ref() == "first" && e.pinned)
    );

    // Clear unpinned leaves only pinned entries.
    hub.history.retain(|e| e.pinned);
    assert_eq!(hub.history.len(), 1);
    assert_eq!(hub.history[0].text.as_ref(), "first");

    // When the copying client exits after capture, selection promotes to
    // compositor-backed text instead of disappearing.
    hub.selection = Some(SelectionDescriptor {
        client: 1,
        source: 42,
        mime_types: vec!["text/plain;charset=utf-8".into()],
        actions: 0,
        compositor_text: None,
        compositor_bytes: None,
    });
    hub.last_captured = Some((1, 42, Arc::from("survives exit")));
    hub.promote_or_clear_client_selection(1, None);
    let promoted = hub.selection.as_ref().expect("selection preserved");
    assert_eq!(promoted.client, 0);
    assert_eq!(promoted.compositor_text.as_deref(), Some("survives exit"));
}

#[test]
fn secret_selections_expire_and_never_outlive_their_source() {
    let secret = SelectionDescriptor {
        client: 1,
        source: 7,
        mime_types: vec![
            "text/plain;charset=utf-8".into(),
            PASSWORD_MANAGER_HINT.into(),
        ],
        actions: 0,
        compositor_text: None,
        compositor_bytes: None,
    };
    let now = Instant::now();
    let mut hub = ClipboardHub {
        queues: HashMap::from([1, 2].map(|client| (client, VecDeque::new()))),
        ..ClipboardHub::default()
    };
    hub.devices.insert(2);
    hub.selection = Some(secret.clone());
    hub.secret = Some((1, 7, now + SECRET_CLIPBOARD_LIFETIME));
    assert_eq!(hub.secret_deadline(2), None);
    assert_eq!(
        hub.secret_deadline(1),
        Some(now + SECRET_CLIPBOARD_LIFETIME)
    );
    // Not yet, and never on another client's thread.
    assert!(!hub.expire_secret(1, now));
    assert!(!hub.expire_secret(2, now + SECRET_CLIPBOARD_LIFETIME));
    assert!(hub.expire_secret(1, now + SECRET_CLIPBOARD_LIFETIME));
    assert!(hub.selection.is_none());
    assert!(hub.secret.is_none());
    assert!(matches!(
        hub.queues[&1].back(),
        Some(ClipboardEvent::Cancelled { source: 7 })
    ));
    assert!(matches!(
        hub.queues[&2].back(),
        Some(ClipboardEvent::Selection(None))
    ));

    // The source going away clears a secret instead of keeping it.
    hub.selection = Some(secret);
    hub.secret = Some((1, 7, now + SECRET_CLIPBOARD_LIFETIME));
    hub.promote_or_clear_client_selection(1, Some(7));
    assert!(hub.selection.is_none());
    assert!(hub.secret.is_none());
    assert!(hub.history.is_empty());
}

#[test]
fn clipboard_setters_must_descend_from_the_focused_process() {
    // 400 (wl-copy) < 300 (pass) < 200 (bash) < 100 (terminal) < 1.
    let parent = |pid: u32| match pid {
        400 => Some(300),
        300 => Some(200),
        200 => Some(100),
        100 | 900 => Some(1),
        _ => None,
    };
    assert!(descends_from(400, 100, parent));
    assert!(descends_from(200, 100, parent));
    assert!(!descends_from(100, 100, parent));
    assert!(!descends_from(900, 100, parent));
    assert!(!descends_from(100, 400, parent));
    // A loop in a stale process table ends.
    assert!(!descends_from(5, 100, |pid| Some(pid + 1)));
}

#[test]
fn keyboard_enter_resends_active_clipboard_selection_before_enter() {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let mut server_connection = Connection::from_stream(server_stream).unwrap();
    let mut client_connection = Connection::from_stream(client_stream).unwrap();
    let mut objects = HashMap::from([
        (1, Object::Display),
        (
            3,
            Object::Keyboard {
                keymap_sent: 1,
                version: 7,
            },
        ),
        (4, Object::DataDevice { version: 3 }),
        (
            5,
            Object::Surface {
                attached: None,
                role: None,
                frame_callbacks: Vec::new(),
                glass_regions: Vec::new(),
                glass_dirty: false,
                buffer_scale: 1,
                pending_buffer_scale: 1,
                damage: None,
                surface_damage: None,
                version: 6,
            },
        ),
    ]);
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let mut input_hub = InputHub::default();
    queue_input(
        &mut input_hub,
        10,
        RoutedInput::KeyboardEnter { surface: 5 },
    );
    let input = Arc::new(Mutex::new(input_hub));
    let mut clip_hub = ClipboardHub::default();
    clip_hub.set_compositor_selection(Arc::from("hello clipboard"));
    clip_hub.queues.clear(); // simulate focus gain after selection was set earlier
    let clipboard = Arc::new(Mutex::new(clip_hub));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let mut context = ClientContext {
        client_id: 10,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_key_serial: None,
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        last_output_size: (800u64 << 32) | 600,
        last_physical_output_size: (800u64 << 32) | 600,
        last_output_scale_120: 120,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0000,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
    };
    send_pending_input(&mut server_connection, &mut objects, &mut context).unwrap();
    // data_offer (device 4, op 0) -> 3x offer (offer, op 0) -> selection (device 4, op 5) -> keyboard.enter (kb 3, op 1)
    let data_offer = client_connection.receive().unwrap();
    assert_eq!((data_offer.sender_id, data_offer.opcode), (4, 0));
    let offer_id = Reader::new(&data_offer.body).uint().unwrap();
    for _ in 0..3 {
        let mime = client_connection.receive().unwrap();
        assert_eq!((mime.sender_id, mime.opcode), (offer_id, 0));
    }
    let selection = client_connection.receive().unwrap();
    assert_eq!((selection.sender_id, selection.opcode), (4, 5));
    assert_eq!(Reader::new(&selection.body).uint().unwrap(), offer_id);
    let enter = client_connection.receive().unwrap();
    assert_eq!((enter.sender_id, enter.opcode), (3, 1));
}

#[test]
fn every_bound_pointer_gets_button_events_with_one_serial() {
    // Firefox binds a second seat and pointer that GTK never reads; the
    // click must still reach GTK's pointer.
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let mut server_connection = Connection::from_stream(server_stream).unwrap();
    let mut client_connection = Connection::from_stream(client_stream).unwrap();
    let mut objects = HashMap::from([
        (1, Object::Display),
        (9, Object::Pointer { version: 7 }),
        (28, Object::Pointer { version: 4 }),
    ]);
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let mut input_hub = InputHub::default();
    queue_input(
        &mut input_hub,
        10,
        RoutedInput::PointerButton {
            button: 0x110,
            pressed: true,
        },
    );
    let input = Arc::new(Mutex::new(input_hub));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let mut context = ClientContext {
        client_id: 10,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_key_serial: None,
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        last_output_size: (800u64 << 32) | 600,
        last_physical_output_size: (800u64 << 32) | 600,
        last_output_scale_120: 120,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0000,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
    };
    send_pending_input(&mut server_connection, &mut objects, &mut context).unwrap();
    let mut serials = Vec::new();
    for pointer in [9, 28] {
        let button = client_connection.receive().unwrap();
        assert_eq!((button.sender_id, button.opcode), (pointer, 3));
        serials.push(Reader::new(&button.body).uint().unwrap());
    }
    assert_eq!(serials[0], serials[1]);
    // Only the version 5+ pointer gets the frame that ends the event.
    let frame = client_connection.receive().unwrap();
    assert_eq!((frame.sender_id, frame.opcode), (9, 5));
    assert_eq!(context.last_pointer_button_serial, Some(serials[0]));
}

#[test]
fn core_v6_v9_and_modern_desktop_protocols_work_end_to_end() {
    let server = test_server(Vec::new());
    let argb = crystal_sys::gpu::Format::Argb8888.fourcc();
    server
        .enable_dmabuf((226u64 << 8) | 128, &[(argb, 0)], &[], None)
        .unwrap();
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 42, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let device = (226u64 << 8) | 128;
    let has_syncobj = crystal_sys::drm::SyncobjDevice::open_device(device).is_ok();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS + GPU_GLOBALS + usize::from(has_syncobj) {
        let msg = client.receive().unwrap();
        let mut r = Reader::new(&msg.body);
        let name = r.uint().unwrap();
        let iface = r.string().unwrap().to_owned();
        let ver = r.uint().unwrap();
        globals.insert(iface, (name, ver));
    }
    // Check upgraded core versions and all new globals are advertised.
    assert_eq!(globals["wl_compositor"].1, 7);
    assert_eq!(globals["wl_shm"].1, 3);
    assert_eq!(globals["wl_seat"].1, 11);
    assert_eq!(globals["wp_fractional_scale_manager_v1"].1, 1);
    assert_eq!(globals["wp_single_pixel_buffer_manager_v1"].1, 1);
    assert_eq!(globals["wp_cursor_shape_manager_v1"].1, 2);
    assert_eq!(globals["xdg_activation_v1"].1, 1);
    assert_eq!(globals["zwp_primary_selection_device_manager_v1"].1, 1);
    assert_eq!(globals["zwp_text_input_manager_v3"].1, 2);
    assert_eq!(globals["zwp_idle_inhibit_manager_v1"].1, 1);
    assert_eq!(globals["zwp_relative_pointer_manager_v1"].1, 1);
    assert_eq!(globals["zwp_pointer_constraints_v1"].1, 1);
    assert_eq!(globals["zwp_keyboard_shortcuts_inhibit_manager_v1"].1, 1);
    assert_eq!(
        globals
            .get("wp_linux_drm_syncobj_manager_v1")
            .map(|(_, v)| *v),
        has_syncobj.then_some(1)
    );

    let bind = |client: &mut Connection, iface: &str, ver: u32, id: u32| {
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(globals[iface].0)
                    .string(iface)
                    .uint(ver)
                    .new_id(id),
            )
            .unwrap();
    };

    // 1. wl_compositor v6 sends preferred_buffer_scale + preferred_buffer_transform.
    bind(&mut client, "wl_compositor", 6, 3);
    client.send(3, 0, Arguments::new().new_id(4)).unwrap(); // wl_surface = 4
    let scale_ev = client.receive().unwrap();
    assert_eq!((scale_ev.sender_id, scale_ev.opcode), (4, 2));
    assert_eq!(Reader::new(&scale_ev.body).int().unwrap(), 1);
    let transform_ev = client.receive().unwrap();
    assert_eq!((transform_ev.sender_id, transform_ev.opcode), (4, 3));
    assert_eq!(Reader::new(&transform_ev.body).uint().unwrap(), 0);

    // 2. wl_shm v2 release().
    bind(&mut client, "wl_shm", 2, 5);
    for _ in 0..2 {
        let fmt = client.receive().unwrap();
        assert_eq!((fmt.sender_id, fmt.opcode), (5, 0));
    }
    client.send(5, 1, Arguments::new()).unwrap(); // wl_shm.release
    let del_shm = client.receive().unwrap();
    assert_eq!((del_shm.sender_id, del_shm.opcode), (1, 1));
    assert_eq!(Reader::new(&del_shm.body).uint().unwrap(), 5);

    // 3. wp_fractional_scale_manager_v1 sends preferred_scale(120).
    bind(&mut client, "wp_fractional_scale_manager_v1", 1, 6);
    client
        .send(6, 1, Arguments::new().new_id(7).object(4))
        .unwrap();
    let frac = client.receive().unwrap();
    assert_eq!((frac.sender_id, frac.opcode), (7, 0));
    assert_eq!(Reader::new(&frac.body).uint().unwrap(), 120);

    // 4. wp_single_pixel_buffer_manager_v1 commits a 1x1 pixel and releases buffer.
    bind(&mut client, "wp_single_pixel_buffer_manager_v1", 1, 8);
    client
        .send(
            8,
            1,
            Arguments::new()
                .new_id(9)
                .uint(0xffff_ffff)
                .uint(0x8000_0000)
                .uint(0x0000_0000)
                .uint(0xffff_ffff),
        )
        .unwrap();
    client
        .send(4, 1, Arguments::new().object(9).int(0).int(0))
        .unwrap();
    client.send(4, 6, Arguments::new()).unwrap();
    let release = client.receive().unwrap();
    assert_eq!((release.sender_id, release.opcode), (9, 0));
    let snaps = server.surfaces();
    assert_eq!(snaps.len(), 1);
    assert_eq!((snaps[0].width, snaps[0].height), (1, 1));
    assert_eq!(&*snaps[0].pixels, &[0xffff_8000]);

    // 5. wl_seat v9 get_pointer, get_keyboard, get_touch + wp_cursor_shape_manager_v1 v2.
    bind(&mut client, "wl_seat", 9, 10);
    let _caps = client.receive().unwrap();
    let _seat_name = client.receive().unwrap();
    client.send(10, 0, Arguments::new().new_id(11)).unwrap(); // wl_pointer = 11
    client.send(10, 2, Arguments::new().new_id(12)).unwrap(); // wl_touch = 12
    client.send(12, 0, Arguments::new()).unwrap(); // wl_touch.release
    let del_touch = client.receive().unwrap();
    assert_eq!((del_touch.sender_id, del_touch.opcode), (1, 1));
    assert_eq!(Reader::new(&del_touch.body).uint().unwrap(), 12);

    // Give surface 4 pointer focus so cursor_shape and pointer lock apply.
    server.input.locked().pointer_focus = Some((42, 4));
    bind(&mut client, "wp_cursor_shape_manager_v1", 2, 13);
    client
        .send(13, 1, Arguments::new().new_id(14).object(11))
        .unwrap();
    // shape 26 = ew_resize -> CursorShape::ResizeHorizontal
    client
        .send(14, 1, Arguments::new().uint(1).uint(26))
        .unwrap();
    client.send(1, 0, Arguments::new().new_id(15)).unwrap(); // sync
    let _done = client.receive().unwrap();
    let _del = client.receive().unwrap();
    assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);

    // 6. zwp_idle_inhibit_manager_v1 sets and clears server.idle_inhibited().
    assert!(!server.idle_inhibited());
    bind(&mut client, "zwp_idle_inhibit_manager_v1", 1, 16);
    client
        .send(16, 1, Arguments::new().new_id(17).object(4))
        .unwrap();
    client.send(1, 0, Arguments::new().new_id(18)).unwrap();
    let _ = client.receive().unwrap();
    let _ = client.receive().unwrap();
    assert!(server.idle_inhibited());
    client.send(17, 0, Arguments::new()).unwrap(); // destroy inhibitor
    let del_inhib = client.receive().unwrap();
    assert_eq!((del_inhib.sender_id, del_inhib.opcode), (1, 1));
    assert_eq!(Reader::new(&del_inhib.body).uint().unwrap(), 17);
    client.send(1, 0, Arguments::new().new_id(19)).unwrap();
    let _ = client.receive().unwrap();
    let _ = client.receive().unwrap();
    assert!(!server.idle_inhibited());

    // 7. xdg_activation_v1 token commit -> done(token) -> activate.
    bind(&mut client, "xdg_activation_v1", 1, 20);
    client.send(20, 1, Arguments::new().new_id(21)).unwrap();
    client
        .send(21, 1, Arguments::new().string("test.app"))
        .unwrap();
    client.send(21, 3, Arguments::new()).unwrap(); // commit
    let token_ev = client.receive().unwrap();
    assert_eq!((token_ev.sender_id, token_ev.opcode), (21, 0));
    let token = Reader::new(&token_ev.body).string().unwrap().to_owned();
    // 128 random bits, in hex.
    assert_eq!(token.len(), 32);
    assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    client
        .send(20, 2, Arguments::new().string(&token).object(4))
        .unwrap();

    // 8. zwp_text_input_manager_v3: enter, then a commit that no input
    // method answers (`done` comes only with input method changes).
    bind(&mut client, "zwp_text_input_manager_v3", 1, 22);
    client
        .send(22, 1, Arguments::new().new_id(23).object(10))
        .unwrap();
    // Surface 4 already has keyboard focus from its first commit, so enter(4) arrives.
    let ti_enter = client.receive().unwrap();
    assert_eq!((ti_enter.sender_id, ti_enter.opcode), (23, 0));
    client.send(23, 1, Arguments::new()).unwrap(); // enable
    client.send(23, 7, Arguments::new()).unwrap(); // commit
    client.send(1, 0, Arguments::new().new_id(200)).unwrap();
    let synced = client.receive().unwrap();
    assert_eq!((synced.sender_id, synced.opcode), (200, 0));
    let _ = client.receive().unwrap(); // delete_id(200)

    // 9. zwp_relative_pointer_manager_v1 + zwp_pointer_constraints_v1 lock_pointer.
    bind(&mut client, "zwp_relative_pointer_manager_v1", 1, 24);
    client
        .send(24, 1, Arguments::new().new_id(25).object(11))
        .unwrap();
    bind(&mut client, "zwp_pointer_constraints_v1", 1, 26);
    client
        .send(
            26,
            1,
            Arguments::new()
                .new_id(27)
                .object(4)
                .object(11)
                .object(0)
                .uint(2),
        )
        .unwrap();
    let locked_ev = client.receive().unwrap();
    assert_eq!((locked_ev.sender_id, locked_ev.opcode), (27, 0));
    assert!(server.pointer_locked());
    // A locked pointer is hidden and stays put: positions go nowhere, the
    // device's deltas arrive as relative motion, in a pointer frame.
    assert_eq!(server.cursor_shape(), CursorShape::Hidden);
    let (x, y) = {
        let hub = server.input.locked();
        (hub.pointer_x, hub.pointer_y)
    };
    server.forward_input(InputEvent::PointerMotion { x: 300.0, y: 300.0 });
    let hub = server.input.locked();
    assert_eq!((hub.pointer_x, hub.pointer_y), (x, y));
    drop(hub);
    server.forward_input(InputEvent::PointerDelta {
        dx: 10.0,
        dy: -5.0,
        unaccel_dx: 4.0,
        unaccel_dy: -2.0,
    });
    let rel_ev = client.receive().unwrap();
    assert_eq!((rel_ev.sender_id, rel_ev.opcode), (25, 0));
    let mut rel = Reader::new(&rel_ev.body);
    let _ = (rel.uint().unwrap(), rel.uint().unwrap());
    let deltas = [(); 4].map(|()| rel.int().unwrap());
    assert_eq!(deltas, [10.0, -5.0, 4.0, -2.0].map(to_fixed));
    let frame_ev = client.receive().unwrap();
    assert_eq!((frame_ev.sender_id, frame_ev.opcode), (11, 5));
    // The lock ends when the keyboard moves to another client.
    let focus = server.input.locked().keyboard_focus;
    server.input.locked().keyboard_focus = Some((7, 1));
    assert!(!server.pointer_locked());
    server.forward_input(InputEvent::PointerDelta {
        dx: 1.0,
        dy: 1.0,
        unaccel_dx: 1.0,
        unaccel_dy: 1.0,
    });
    let unlocked_ev = client.receive().unwrap();
    assert_eq!((unlocked_ev.sender_id, unlocked_ev.opcode), (27, 1));
    let _rel = client.receive().unwrap();
    let _frame = client.receive().unwrap();
    assert_ne!(server.cursor_shape(), CursorShape::Hidden);
    server.input.locked().keyboard_focus = focus;
    // A null cursor surface hides the pointer; a surface shows it again.
    client
        .send(11, 0, Arguments::new().uint(0).object(0).int(0).int(0))
        .unwrap();
    client.send(1, 0, Arguments::new().new_id(201)).unwrap();
    let _ = (client.receive().unwrap(), client.receive().unwrap());
    assert_eq!(server.cursor_shape(), CursorShape::Hidden);
    client.send(3, 0, Arguments::new().new_id(202)).unwrap(); // wl_surface
    client
        .send(11, 0, Arguments::new().uint(0).object(202).int(0).int(0))
        .unwrap();
    client.send(1, 0, Arguments::new().new_id(203)).unwrap();
    loop {
        let event = client.receive().unwrap();
        if event.sender_id == 203 {
            break;
        }
    }
    let _ = client.receive().unwrap(); // delete_id(203)
    assert_eq!(server.cursor_shape(), CursorShape::Arrow);

    // 10. zwp_keyboard_shortcuts_inhibit_manager_v1 sends active().
    bind(
        &mut client,
        "zwp_keyboard_shortcuts_inhibit_manager_v1",
        1,
        28,
    );
    client
        .send(28, 1, Arguments::new().new_id(29).object(4).object(10))
        .unwrap();
    let active_ev = client.receive().unwrap();
    assert_eq!((active_ev.sender_id, active_ev.opcode), (29, 0));

    // 11. zwp_primary_selection_device_manager_v1 sets selection and receives offer.
    bind(
        &mut client,
        "zwp_primary_selection_device_manager_v1",
        1,
        33,
    );
    client.send(33, 0, Arguments::new().new_id(34)).unwrap(); // source
    client
        .send(33, 1, Arguments::new().new_id(35).object(10))
        .unwrap(); // device
    client
        .send(34, 0, Arguments::new().string("text/plain"))
        .unwrap();
    client
        .send(35, 0, Arguments::new().object(34).uint(1))
        .unwrap();
    let p_offer_ev = client.receive().unwrap();
    assert_eq!((p_offer_ev.sender_id, p_offer_ev.opcode), (35, 0));
    let offer_id = Reader::new(&p_offer_ev.body).uint().unwrap();
    let p_mime_ev = client.receive().unwrap();
    assert_eq!((p_mime_ev.sender_id, p_mime_ev.opcode), (offer_id, 0));
    let p_sel_ev = client.receive().unwrap();
    assert_eq!((p_sel_ev.sender_id, p_sel_ev.opcode), (35, 1));
    assert_eq!(Reader::new(&p_sel_ev.body).uint().unwrap(), offer_id);

    drop(client);
    let _ = thread.join();
}

#[test]
fn viewporter_crops_scales_and_validates_bounds() {
    let server = test_server(Vec::new());
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 43, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let msg = client.receive().unwrap();
        let mut r = Reader::new(&msg.body);
        let name = r.uint().unwrap();
        let iface = r.string().unwrap().to_owned();
        let ver = r.uint().unwrap();
        globals.insert(iface, (name, ver));
    }
    let bind = |client: &mut Connection, iface: &str, ver: u32, id: u32| {
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(globals[iface].0)
                    .string(iface)
                    .uint(ver)
                    .new_id(id),
            )
            .unwrap();
    };
    bind(&mut client, "wl_compositor", 4, 3);
    bind(&mut client, "wl_shm", 1, 4);
    for _ in 0..2 {
        let _ = client.receive().unwrap();
    }
    bind(&mut client, "wp_viewporter", 1, 5);
    bind(&mut client, "wp_single_pixel_buffer_manager_v1", 1, 6);

    client.send(3, 0, Arguments::new().new_id(7)).unwrap(); // wl_surface = 7
    client
        .send(5, 1, Arguments::new().new_id(8).object(7))
        .unwrap(); // wp_viewport = 8

    // 2x2 SHM buffer: [red, green; blue, white]
    let mut file = memfd().unwrap();
    file.set_len(16).unwrap();
    let src_pixels: [u32; 4] = [0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff];
    for p in src_pixels {
        file.write_all(&p.to_ne_bytes()).unwrap();
    }
    file.seek(SeekFrom::Start(0)).unwrap();
    client
        .send_fd(4, 0, Arguments::new().new_id(9).int(16), file.as_fd())
        .unwrap();
    client
        .send(
            9,
            0,
            Arguments::new()
                .new_id(10)
                .int(0)
                .int(2)
                .int(2)
                .int(8)
                .uint(0),
        )
        .unwrap();

    // Crop bottom-right 1x1 pixel (white) and scale to 3x2.
    client
        .send(8, 1, Arguments::new().int(256).int(256).int(256).int(256))
        .unwrap();
    client.send(8, 2, Arguments::new().int(3).int(2)).unwrap();
    client
        .send(7, 1, Arguments::new().object(10).int(0).int(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    let rel = client.receive().unwrap();
    assert_eq!((rel.sender_id, rel.opcode), (10, 0));
    let snaps = server.surfaces();
    assert_eq!((snaps[0].width, snaps[0].height), (3, 2));
    assert_eq!(&*snaps[0].pixels, &[0xffff_ffff; 6]);

    // Unset source, attach single-pixel buffer stretched to 3x2.
    client
        .send(
            8,
            1,
            Arguments::new().int(-256).int(-256).int(-256).int(-256),
        )
        .unwrap();
    client
        .send(
            6,
            1,
            Arguments::new()
                .new_id(11)
                .uint(0x1100_0000)
                .uint(0x2200_0000)
                .uint(0x3300_0000)
                .uint(0xffff_ffff),
        )
        .unwrap();
    client
        .send(7, 1, Arguments::new().object(11).int(0).int(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    let rel2 = client.receive().unwrap();
    assert_eq!((rel2.sender_id, rel2.opcode), (11, 0));
    let snaps = server.surfaces();
    assert_eq!((snaps[0].width, snaps[0].height), (3, 2));
    assert_eq!(&*snaps[0].pixels, &[0xff11_2233; 6]);

    // Destroying wp_viewport sends wl_display.delete_id(8).
    client.send(8, 0, Arguments::new()).unwrap();
    let del = client.receive().unwrap();
    assert_eq!((del.sender_id, del.opcode), (1, 1));
    assert_eq!(Reader::new(&del.body).uint().unwrap(), 8);

    drop(client);
    let _ = thread.join();
}

#[test]
fn per_window_layout_switching_saves_and_restores_groups_on_focus() {
    let mut hub = InputHub {
        num_layouts: 2,
        per_window_layout: true,
        ..InputHub::default()
    };

    // Focus window A (client 1, surface 10) -> starts at group 0.
    set_keyboard_focus(&mut hub, Some((1, 10)));
    assert_eq!(hub.current_group, 0);
    assert_eq!(hub.pending_group_change.take(), None);

    // Switch window A to group 1.
    hub.current_group = 1;
    hub.window_layouts.insert((1, 10), 1);

    // Switch focus to window B (client 2, surface 20) -> restores group 0.
    set_keyboard_focus(&mut hub, Some((2, 20)));
    assert_eq!(hub.current_group, 0);
    assert_eq!(hub.pending_group_change.take(), Some(0));
    assert!(hub.queues.get(&2).is_some_and(|q| {
        q.iter()
            .any(|ev| matches!(ev, RoutedInput::Modifiers { group: 0, .. }))
    }));

    // Switch focus back to window A -> restores group 1.
    set_keyboard_focus(&mut hub, Some((1, 10)));
    assert_eq!(hub.current_group, 1);
    assert_eq!(hub.pending_group_change.take(), Some(1));
    assert!(hub.queues.get(&1).is_some_and(|q| {
        q.iter()
            .any(|ev| matches!(ev, RoutedInput::Modifiers { group: 1, .. }))
    }));
}

#[test]
fn fractional_scale_and_hidpi_buffers_preserve_physical_resolution_and_update_live() {
    assert_eq!(
        InnerServer::logical_output_size(1920, 1080, 120),
        (1920, 1080)
    );
    assert_eq!(
        InnerServer::logical_output_size(2560, 1440, 150),
        (2048, 1152)
    );
    assert_eq!(
        InnerServer::logical_output_size(1920, 1080, 180),
        (1280, 720)
    );
    assert_eq!(
        InnerServer::logical_output_size(3840, 2160, 240),
        (1920, 1080)
    );
    assert_eq!(
        InnerServer::logical_output_size(1170, 2532, 360),
        (390, 844)
    );

    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let output_size = Arc::new(AtomicU64::new((2048u64 << 32) | 1152));
    let physical_output_size = Arc::new(AtomicU64::new((2560u64 << 32) | 1440));
    let output_scale_120 = Arc::new(AtomicU32::new(150)); // 125%
    let bell = Arc::new(Bell::default());
    let shared = ClientShared {
        bell: Arc::clone(&bell),
        surfaces: Arc::clone(&surfaces),
        presentation: Arc::new(AtomicU64::new(0)),
        keymap: Arc::new(Mutex::new(None)),
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&physical_output_size),
        output_scale_120: Arc::clone(&output_scale_120),
        input: Arc::new(Mutex::new(InputHub::default())),
        clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
        theme: Arc::default(),
        gpu: GpuShared::default(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
    };
    let thread = std::thread::spawn(move || serve_client(server_stream, 42, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();

    // Discover globals.
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS {
        let msg = client.receive().unwrap();
        let mut r = Reader::new(&msg.body);
        let name = r.uint().unwrap();
        let iface = r.string().unwrap().to_owned();
        let ver = r.uint().unwrap();
        globals.insert(iface, (name, ver));
    }
    let bind = |c: &mut Connection, iface: &str, ver: u32, id: u32| {
        let &(name, _) = globals.get(iface).unwrap();
        c.send(
            2,
            0,
            Arguments::new().uint(name).string(iface).uint(ver).uint(id),
        )
        .unwrap();
    };

    // Bind wl_compositor v6, wl_shm, wl_output v4, wp_viewporter, wp_fractional_scale_manager_v1.
    bind(&mut client, "wl_compositor", 6, 3);
    bind(&mut client, "wl_shm", 1, 4);
    bind(&mut client, "wl_output", 4, 5);
    bind(&mut client, "wp_viewporter", 1, 6);
    bind(&mut client, "wp_fractional_scale_manager_v1", 1, 7);

    // Drain shm formats (2) + wl_output (geometry, mode, scale, name, description, done).
    let mut output_mode = None;
    let mut output_scale = None;
    for _ in 0..8 {
        let msg = client.receive().unwrap();
        if msg.sender_id == 5 && msg.opcode == 1 {
            let mut r = Reader::new(&msg.body);
            let _flags = r.uint().unwrap();
            output_mode = Some((r.int().unwrap(), r.int().unwrap()));
        } else if msg.sender_id == 5 && msg.opcode == 3 {
            output_scale = Some(Reader::new(&msg.body).int().unwrap());
        }
    }
    assert_eq!(output_mode, Some((2560, 1440)));
    assert_eq!(output_scale, Some(2));

    // Create surface 8 -> expects preferred_buffer_scale(2) + preferred_buffer_transform(0).
    client.send(3, 0, Arguments::new().new_id(8)).unwrap();
    let pref_scale = client.receive().unwrap();
    assert_eq!((pref_scale.sender_id, pref_scale.opcode), (8, 2));
    assert_eq!(Reader::new(&pref_scale.body).int().unwrap(), 2);
    let pref_transform = client.receive().unwrap();
    assert_eq!((pref_transform.sender_id, pref_transform.opcode), (8, 3));

    // Attach wp_viewport (9) and wp_fractional_scale_v1 (10) -> expects preferred_scale(150).
    client
        .send(6, 1, Arguments::new().new_id(9).object(8))
        .unwrap();
    client
        .send(7, 1, Arguments::new().new_id(10).object(8))
        .unwrap();
    let fs_msg = client.receive().unwrap();
    assert_eq!((fs_msg.sender_id, fs_msg.opcode), (10, 0));
    assert_eq!(Reader::new(&fs_msg.body).uint().unwrap(), 150);

    // Commit a 25x15 HiDPI SHM buffer with viewport destination 20x12 (1.25x):
    // compositor must keep full 25x15 physical pixels while logical size is 20x12.
    let mut file = memfd().unwrap();
    let bytes = vec![0xaa_u8; 25 * 15 * 4];
    file.write_all(&bytes).unwrap();
    client
        .send_fd(
            4,
            0,
            Arguments::new().new_id(11).int(bytes.len() as i32),
            file.as_fd(),
        )
        .unwrap();
    client
        .send(
            11,
            0,
            Arguments::new()
                .new_id(12)
                .int(0)
                .int(25)
                .int(15)
                .int(25 * 4)
                .uint(0),
        )
        .unwrap();
    client.send(9, 2, Arguments::new().int(20).int(12)).unwrap();
    client
        .send(8, 1, Arguments::new().object(12).int(0).int(0))
        .unwrap();
    client.send(8, 6, Arguments::new()).unwrap();
    // Sync to ensure commit processed.
    client.send(1, 0, Arguments::new().new_id(13)).unwrap();
    loop {
        let msg = client.receive().unwrap();
        if msg.sender_id == 13 && msg.opcode == 0 {
            break;
        }
    }
    {
        let snaps = surfaces.locked();
        assert_eq!(snaps.len(), 1);
        assert_eq!((snaps[0].width, snaps[0].height), (20, 12));
        assert_eq!(snaps[0].buffer_size, (25, 15));
        assert_eq!(snaps[0].pixels.len(), 25 * 15);
    }

    // Live-update scale to 150% (180) and verify wp_fractional_scale_v1 receives 180.
    output_size.store((1707u64 << 32) | 960, Ordering::Release);
    output_scale_120.store(180, Ordering::Release);
    bell.ring_clients();
    client.send(1, 0, Arguments::new().new_id(14)).unwrap();
    let mut got_fs_180 = false;
    let mut got_pref_2 = false;
    let mut got_sync = false;
    while !(got_fs_180 && got_pref_2 && got_sync) {
        let msg = client.receive().unwrap();
        if msg.sender_id == 10 && msg.opcode == 0 {
            assert_eq!(Reader::new(&msg.body).uint().unwrap(), 180);
            got_fs_180 = true;
        } else if msg.sender_id == 8 && msg.opcode == 2 {
            assert_eq!(Reader::new(&msg.body).int().unwrap(), 2);
            got_pref_2 = true;
        } else if msg.sender_id == 14 && msg.opcode == 0 {
            got_sync = true;
        }
    }
    assert!(
        got_fs_180,
        "expected wp_fractional_scale_v1.preferred_scale(180)"
    );
    assert!(got_pref_2, "expected wl_surface.preferred_buffer_scale(2)");

    drop(client);
    let _ = thread.join();
}

/// Runs a client against `serve_client` with or without GPU buffer
/// sharing, returning the connection, its globals, and the shared state.
/// A test client and the server state it talks to.
type ColorClient = (
    Connection,
    HashMap<String, u32>,
    Arc<Mutex<SurfaceList>>,
    GpuShared,
    Arc<Bell>,
    JoinHandle<io::Result<()>>,
);

fn color_client(gpu_renderer: bool) -> ColorClient {
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let bell = Arc::new(Bell::default());
    let gpu = GpuShared::default();
    if gpu_renderer {
        *gpu.dmabuf.locked() = Some(Arc::new(DmabufSupport {
            main_device: 0,
            formats: vec![(crystal_sys::gpu::Format::Argb8888.fourcc(), 0)],
            scanout: Vec::new(),
            table: memfd().unwrap(),
            syncobj: None,
        }));
    }
    let shared = ClientShared {
        bell: Arc::clone(&bell),
        surfaces: Arc::clone(&surfaces),
        presentation: Arc::new(AtomicU64::new(0)),
        keymap: Arc::new(Mutex::new(None)),
        output_size: Arc::new(AtomicU64::new((64u64 << 32) | 64)),
        physical_output_size: Arc::new(AtomicU64::new((64u64 << 32) | 64)),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::new(Mutex::new(InputHub::default())),
        clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
        theme: Arc::default(),
        gpu: gpu.clone(),
        a11y: Arc::default(),
        sandbox: Arc::default(),
        pending_clients: Arc::default(),
    };
    let thread = std::thread::spawn(move || serve_client(server_stream, 7, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    for _ in 0..PUBLIC_GLOBALS + if gpu_renderer { GPU_GLOBALS } else { 0 } {
        let msg = client.receive().unwrap();
        let mut r = Reader::new(&msg.body);
        let name = r.uint().unwrap();
        globals.insert(r.string().unwrap().to_owned(), name);
    }
    (client, globals, surfaces, gpu, bell, thread)
}

fn color_bind(
    client: &mut Connection,
    globals: &HashMap<String, u32>,
    iface: &str,
    version: u32,
    id: u32,
) {
    client
        .send(
            2,
            0,
            Arguments::new()
                .uint(globals[iface])
                .string(iface)
                .uint(version)
                .uint(id),
        )
        .unwrap();
}

/// The manager's capability events, up to `done`.
fn color_capabilities(client: &mut Connection, id: u32) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
    let (mut features, mut tfs, mut primaries) = (Vec::new(), Vec::new(), Vec::new());
    loop {
        let msg = client.receive().unwrap();
        assert_eq!(msg.sender_id, id);
        let value = || Reader::new(&msg.body).uint().unwrap();
        match msg.opcode {
            0 => assert_eq!(value(), 0, "only the perceptual intent"),
            1 => features.push(value()),
            2 => tfs.push(value()),
            3 => primaries.push(value()),
            4 => return (features, tfs, primaries),
            other => panic!("unexpected wp_color_manager_v1 event {other}"),
        }
    }
}

fn color_sync(client: &mut Connection, callback: u32) -> Vec<Message> {
    client
        .send(1, 0, Arguments::new().new_id(callback))
        .unwrap();
    let mut events = Vec::new();
    loop {
        let msg = client.receive().unwrap();
        if msg.sender_id == callback && msg.opcode == 0 {
            return events;
        }
        events.push(msg);
    }
}

/// The previous request was a protocol error: the server hangs up
/// before answering a sync.
fn color_disconnected(client: &mut Connection, callback: u32) {
    let _ = client.send(1, 0, Arguments::new().new_id(callback));
    while let Ok(msg) = client.receive() {
        assert!(
            !(msg.sender_id == callback && msg.opcode == 0),
            "the server accepted an invalid request"
        );
    }
}

#[test]
fn color_management_describes_the_output_and_hdr_surfaces() {
    let (mut client, globals, surfaces, gpu, bell, thread) = color_client(true);
    assert!(globals.contains_key("wp_color_manager_v1"));
    color_bind(&mut client, &globals, "wp_color_manager_v1", 1, 3);
    let (features, tfs, primaries) = color_capabilities(&mut client, 3);
    assert_eq!(features, vec![1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(tfs, vec![9, 10, 2, 1, 5, 11, 13]);
    assert_eq!(primaries, vec![1, 6, 8, 9, 10]);
    color_bind(&mut client, &globals, "wl_compositor", 6, 4);
    color_bind(&mut client, &globals, "wl_output", 4, 5);
    color_bind(&mut client, &globals, "wl_shm", 1, 6);
    client.send(4, 0, Arguments::new().new_id(7)).unwrap();
    color_sync(&mut client, 100);

    // The SDR output: sRGB, with information.
    client
        .send(3, 1, Arguments::new().new_id(8).object(5))
        .unwrap();
    client.send(8, 1, Arguments::new().new_id(9)).unwrap();
    let events = color_sync(&mut client, 101);
    let ready = events.iter().find(|m| m.sender_id == 9).unwrap();
    assert_eq!(ready.opcode, 1);
    let sdr_identity = Reader::new(&ready.body).uint().unwrap();
    assert_ne!(sdr_identity, 0);
    client.send(9, 1, Arguments::new().new_id(10)).unwrap();
    let info = color_sync(&mut client, 102);
    let info: Vec<_> = info.iter().filter(|m| m.sender_id == 10).collect();
    assert_eq!(info.last().unwrap().opcode, 0, "info ends with done");
    let tf = info.iter().find(|m| m.opcode == 5).unwrap();
    assert_eq!(Reader::new(&tf.body).uint().unwrap(), 9);

    // A BT.2100 PQ surface description, committed with a buffer.
    client.send(3, 5, Arguments::new().new_id(11)).unwrap();
    client.send(11, 1, Arguments::new().uint(11)).unwrap();
    client.send(11, 3, Arguments::new().uint(6)).unwrap();
    client.send(11, 8, Arguments::new().uint(4000)).unwrap();
    client.send(11, 0, Arguments::new().new_id(12)).unwrap();
    client
        .send(3, 2, Arguments::new().new_id(13).object(7))
        .unwrap();
    client
        .send(13, 1, Arguments::new().object(12).uint(0))
        .unwrap();
    let mut file = memfd().unwrap();
    file.write_all(&[0x80; 4 * 4]).unwrap();
    client
        .send_fd(6, 0, Arguments::new().new_id(14).int(16), file.as_fd())
        .unwrap();
    client
        .send(
            14,
            0,
            Arguments::new()
                .new_id(15)
                .int(0)
                .int(2)
                .int(2)
                .int(8)
                .uint(0),
        )
        .unwrap();
    client
        .send(7, 1, Arguments::new().object(15).int(0).int(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    let events = color_sync(&mut client, 103);
    assert!(events.iter().any(|m| m.sender_id == 12 && m.opcode == 1));
    assert_eq!(
        surfaces.locked()[0].color,
        Some(crate::desktop::SurfaceColor {
            transfer: crate::desktop::Transfer::Pq,
            primaries: crate::desktop::ColorPrimaries::Bt2020,
            max_nits: 4000,
            reference_nits: 0,
        })
    );

    // The output turns HDR: outputs and feedback hear of it.
    client
        .send(3, 3, Arguments::new().new_id(16).object(7))
        .unwrap();
    color_sync(&mut client, 108);
    *gpu.color.locked() = (
        1,
        OutputDescription {
            hdr: true,
            max_nits: Some(800),
            ..OutputDescription::default()
        },
    );
    bell.ring_clients();
    // The client thread notices the bell on its own schedule.
    let mut events = Vec::new();
    for callback in 200..250 {
        events.extend(color_sync(&mut client, callback));
        if events.iter().any(|m| m.sender_id == 16) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(events.iter().any(|m| m.sender_id == 8 && m.opcode == 0));
    assert!(events.iter().any(|m| m.sender_id == 5 && m.opcode == 2));
    let preferred = events.iter().find(|m| m.sender_id == 16).unwrap();
    assert_ne!(Reader::new(&preferred.body).uint().unwrap(), sdr_identity);
    client.send(16, 1, Arguments::new().new_id(17)).unwrap();
    client.send(17, 1, Arguments::new().new_id(18)).unwrap();
    let info = color_sync(&mut client, 105);
    let tf = info
        .iter()
        .find(|m| m.sender_id == 18 && m.opcode == 5)
        .unwrap();
    assert_eq!(Reader::new(&tf.body).uint().unwrap(), 11);

    // Unsetting goes back to sRGB at the next commit.
    client.send(13, 2, Arguments::new()).unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    color_sync(&mut client, 106);
    assert_eq!(surfaces.locked()[0].color, None);

    // Client-made descriptions carry no information.
    client.send(12, 1, Arguments::new().new_id(19)).unwrap();
    color_disconnected(&mut client, 107);
    drop(client);
    let _ = thread.join();
}

/// Pointer motion holds `input` and then takes `clipboard`; a primary
/// selection set while the pointer moves must not take them the other way
/// round (selecting text by dragging froze the desktop).
#[test]
fn primary_selection_keeps_the_input_then_clipboard_lock_order() {
    let (server_stream, _client_stream) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_stream(server_stream).unwrap();
    let mut objects = HashMap::from([
        (1, Object::Display),
        (
            5,
            Object::PrimarySelectionSource {
                mime_types: vec!["text/plain".into()],
                usage: PrimarySourceUse::Unused,
            },
        ),
        (6, Object::PrimarySelectionDevice),
    ]);
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let input = Arc::new(Mutex::new(InputHub::default()));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let mut context = ClientContext {
        client_id: 10,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_key_serial: None,
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        last_output_size: (800u64 << 32) | 600,
        last_physical_output_size: (800u64 << 32) | 600,
        last_output_scale_120: 120,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0000,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
    };
    let set_selection = Message {
        sender_id: 6,
        opcode: 0,
        body: [5u32, 1]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .collect(),
        fds: Default::default(),
    };
    // Stands in for pointer motion: input held, then clipboard wanted.
    let held = input.locked();
    let clipboard_free = std::thread::scope(|scope| {
        let handler = scope.spawn(|| {
            dispatch(&mut connection, &mut objects, set_selection, &mut context).unwrap();
        });
        let mut free = true;
        for _ in 0..100 {
            if clipboard.try_lock().is_err() {
                free = false;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        drop(held);
        handler.join().unwrap();
        free
    });
    assert!(
        clipboard_free,
        "set_selection held the clipboard while waiting for input"
    );
    assert!(clipboard.locked().primary_selection.is_some());
}

/// A client thread that panics while holding shared locks takes down only
/// itself: the compositor and every later client keep working.
#[test]
fn poisoned_locks_from_a_panicked_client_do_not_stop_the_compositor() {
    let server = test_server(Vec::new());
    std::thread::scope(|scope| {
        let _ = scope
            .spawn(|| {
                let _surfaces = server.surfaces.lock().unwrap();
                let _input = server.input.lock().unwrap();
                let _clipboard = server.clipboard.lock().unwrap();
                panic!("client thread panics holding locks");
            })
            .join();
    });
    assert!(server.input.is_poisoned() && server.clipboard.is_poisoned());

    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 45, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    client.send(1, 0, Arguments::new().new_id(3)).unwrap();
    expect_event(&mut client, 3, 0);

    server.forward_input(InputEvent::PointerMotion { x: 10.0, y: 10.0 });
    server.forward_input(InputEvent::Key {
        key: 30,
        pressed: true,
    });
    assert!(server.surfaces().is_empty());

    drop(client);
    let _ = thread.join();
}

/// While slow apps hold every capture slot, the newest copy waits and is
/// recorded once a slot frees; only older waiting copies are dropped.
#[test]
fn the_newest_copy_is_recorded_though_every_capture_slot_is_busy() {
    use super::clipboard::ClipboardCapture;
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::with_compositor().unwrap());
    let copy = |source: u32| {
        let (reader, writer) = crystal_sys::pipe::nonblocking_read_pipe().unwrap();
        spawn_clipboard_capture(
            &mut clipboard.locked(),
            ClipboardCapture {
                reader,
                source: (1, source),
                mime_type: "text/plain".into(),
            },
            &clipboard,
            &bell,
        );
        writer
    };
    let slow = [copy(1), copy(2)];
    let _ = copy(3).write_all(b"older");
    let mut newest = copy(4);
    newest.write_all(b"newest").unwrap();
    drop(newest);
    assert!(clipboard.locked().history.is_empty());
    assert_eq!(clipboard.locked().captures_running, 2);
    drop(slow);
    let deadline = Instant::now() + Duration::from_secs(10);
    while clipboard.locked().captures_running > 0 {
        assert!(Instant::now() < deadline, "captures never finished");
        std::thread::sleep(Duration::from_millis(5));
    }
    let hub = clipboard.locked();
    let texts: Vec<&str> = hub
        .history
        .iter()
        .map(|entry| entry.text.as_ref())
        .collect();
    assert_eq!(texts, ["newest"]);
}

#[test]
fn only_steadily_drawing_surfaces_keep_spare_pixels() {
    use super::buffer::{SparePixels, drop_unused_spares, spares_deadline};
    let frame = || Some((Arc::from([1u32, 2]), DamageHistory::default()));
    let start = Instant::now();
    // One commit, or one long after the last, leaves nothing behind.
    let (_, spare) = SparePixels::after_commit(None, frame(), start).into_parts();
    assert!(spare.is_none());
    let later = start + Duration::from_secs(60);
    let (_, spare) = SparePixels::after_commit(Some(start), frame(), later).into_parts();
    assert!(spare.is_none());
    // A blinking cursor keeps its spare until it stops.
    let blink = start + Duration::from_millis(500);
    let mut spares = HashMap::from([(1, SparePixels::after_commit(Some(start), frame(), blink))]);
    drop_unused_spares(&mut spares, blink + Duration::from_millis(500));
    assert!(
        spares
            .remove(&1)
            .is_some_and(|s| s.into_parts().1.is_some())
    );
    let mut spares = HashMap::from([(1, SparePixels::after_commit(Some(start), frame(), blink))]);
    // Once it stops, one deadline frees them and no other follows.
    let due = spares_deadline(&spares).unwrap();
    assert!(due > blink);
    drop_unused_spares(&mut spares, due);
    assert!(spares.is_empty());
    assert_eq!(spares_deadline(&spares), None);
    // A lone commit holds nothing, so it needs no wakeup.
    let lone = HashMap::from([(1, SparePixels::after_commit(None, frame(), start))]);
    assert_eq!(spares_deadline(&lone), None);
}

#[test]
fn selections_accept_reasserting_same_source_with_added_targets() {
    let (server_stream, _client_stream) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_stream(server_stream).unwrap();
    let mut objects = HashMap::from([
        (1, Object::Display),
        (
            5,
            Object::DataSource {
                version: 3,
                mime_types: vec!["text/plain;charset=utf-8".into()],
                actions: None,
                usage: DataSourceUse::Unused,
            },
        ),
        (6, Object::DataDevice { version: 3 }),
        (
            8,
            Object::PrimarySelectionSource {
                mime_types: vec!["text/plain;charset=utf-8".into()],
                usage: PrimarySourceUse::Unused,
            },
        ),
        (9, Object::PrimarySelectionDevice),
    ]);
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let input = Arc::new(Mutex::new(InputHub {
        keyboard_focus: Some((10, 2)),
        shell_ready: true,
        ..InputHub::default()
    }));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    {
        let mut hub = clipboard.locked();
        hub.devices.insert(10);
        hub.primary_devices.insert(10);
        hub.queues.insert(10, VecDeque::new());
    }
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let mut context = ClientContext {
        client_id: 10,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_output_size: (800u64 << 32) | 600,
        last_physical_output_size: (800u64 << 32) | 600,
        last_output_scale_120: 120,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        last_key_serial: None,
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0000,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
    };
    let set_selection = || Message {
        sender_id: 6,
        opcode: 1,
        body: Arguments::new().object(5).uint(2).finish(),
        fds: Vec::new(),
    };
    let offer_save_targets = Message {
        sender_id: 5,
        opcode: 0,
        body: Arguments::new().string("SAVE_TARGETS").finish(),
        fds: Vec::new(),
    };
    dispatch(&mut connection, &mut objects, set_selection(), &mut context).unwrap();
    dispatch(
        &mut connection,
        &mut objects,
        offer_save_targets,
        &mut context,
    )
    .unwrap();
    dispatch(&mut connection, &mut objects, set_selection(), &mut context).unwrap();

    {
        let mut hub = clipboard.locked();
        let selection = hub.selection.as_ref().expect("selection should stay set");
        assert_eq!(
            selection.mime_types,
            vec!["text/plain;charset=utf-8", "SAVE_TARGETS"]
        );
        let events: Vec<_> = hub.queues.get_mut(&10).unwrap().drain(..).collect();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, ClipboardEvent::Cancelled { .. })),
            "re-asserting the same selection source must not cancel it"
        );
        let send_count = events
            .iter()
            .filter(|event| matches!(event, ClipboardEvent::Send { .. }))
            .count();
        assert_eq!(send_count, 1, "capture must not run twice for one source");
        // Another client supersedes the selection; a stale in-flight
        // set_selection on source 5 must be ignored without a protocol error.
        hub.set_compositor_selection(Arc::from("other"));
    }
    dispatch(&mut connection, &mut objects, set_selection(), &mut context).unwrap();
    assert_eq!(
        clipboard
            .locked()
            .selection
            .as_ref()
            .map(|selection| selection.client),
        Some(0)
    );

    // Reusing a drag source as a selection must still be rejected.
    objects.insert(
        7,
        Object::DataSource {
            version: 3,
            mime_types: vec!["text/plain".into()],
            actions: Some(1),
            usage: DataSourceUse::Drag,
        },
    );
    let drag_as_selection = Message {
        sender_id: 6,
        opcode: 1,
        body: Arguments::new().object(7).uint(3).finish(),
        fds: Vec::new(),
    };
    assert!(
        dispatch(
            &mut connection,
            &mut objects,
            drag_as_selection,
            &mut context
        )
        .is_err()
    );

    // Primary selection accepts reasserting the same source with added targets.
    let set_primary = || Message {
        sender_id: 9,
        opcode: 0,
        body: Arguments::new().object(8).uint(2).finish(),
        fds: Vec::new(),
    };
    let offer_extra = Message {
        sender_id: 8,
        opcode: 0,
        body: Arguments::new().string("UTF8_STRING").finish(),
        fds: Vec::new(),
    };
    dispatch(&mut connection, &mut objects, set_primary(), &mut context).unwrap();
    dispatch(&mut connection, &mut objects, offer_extra, &mut context).unwrap();
    dispatch(&mut connection, &mut objects, set_primary(), &mut context).unwrap();

    let hub = clipboard.locked();
    let selection = hub
        .primary_selection
        .as_ref()
        .expect("primary selection should stay set");
    assert_eq!(
        selection.mime_types,
        vec!["text/plain;charset=utf-8", "UTF8_STRING"]
    );
    assert!(
        !hub.queues
            .get(&10)
            .unwrap()
            .iter()
            .any(|event| matches!(event, ClipboardEvent::PrimaryCancelled { .. }))
    );
}

#[test]
fn data_offer_receive_for_unoffered_mime_closes_fd_without_protocol_error() {
    use std::io::Read;
    let (server_stream, _client_stream) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_stream(server_stream).unwrap();
    let mut objects = HashMap::from([
        (1, Object::Display),
        (
            0xff00_0000,
            Object::DataOffer {
                version: 3,
                source_client: 9,
                source: 5,
                mime_types: vec!["text/plain".into()],
                drag: false,
                accepted: None,
                source_actions: 0,
                target_actions: 0,
                preferred_action: 0,
                chosen_action: 0,
                dropped: false,
                left: false,
                finished: false,
                compositor_text: None,
                compositor_bytes: None,
            },
        ),
    ]);
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let input = Arc::new(Mutex::new(InputHub::default()));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let mut context = ClientContext {
        client_id: 10,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_output_size: (800u64 << 32) | 600,
        last_physical_output_size: (800u64 << 32) | 600,
        last_output_scale_120: 120,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        last_key_serial: None,
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0001,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
    };
    let (mut reader, writer) = crystal_sys::pipe::nonblocking_read_pipe().unwrap();
    let receive = Message {
        sender_id: 0xff00_0000,
        opcode: 1,
        body: Arguments::new().string("text/html").finish(),
        fds: vec![writer.into()],
    };
    dispatch(&mut connection, &mut objects, receive, &mut context).unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(reader.read(&mut buf).unwrap(), 0);
}

#[test]
fn region_subtraction_cuts_holes_and_edges() {
    use super::surface::subtract_rectangle;
    let area = |rects: &[(i32, i32, u32, u32)]| -> u64 {
        rects.iter().map(|r| u64::from(r.2) * u64::from(r.3)).sum()
    };
    // A hole in the middle leaves a frame of four pieces.
    let framed = subtract_rectangle(&[(0, 0, 100, 100)], (25, 25, 50, 50));
    assert_eq!(framed.len(), 4);
    assert_eq!(area(&framed), 100 * 100 - 50 * 50);
    // A shadow trimmed off the right and bottom edges.
    let trimmed = subtract_rectangle(&[(0, 0, 100, 100)], (90, 0, 10, 100));
    assert_eq!(trimmed, [(0, 0, 90, 100)]);
    // Disjoint cuts change nothing; a covering cut removes everything.
    assert_eq!(
        subtract_rectangle(&[(0, 0, 10, 10)], (20, 20, 5, 5)),
        [(0, 0, 10, 10)]
    );
    assert!(subtract_rectangle(&[(5, 5, 10, 10)], (0, 0, 50, 50)).is_empty());
}

#[test]
fn linux_dmabuf_v6_feedback_has_no_main_device_and_flags_sampling() {
    let server = test_server(Vec::new());
    let argb = crystal_sys::gpu::Format::Argb8888.fourcc();
    let device = (226u64 << 8) | 128;
    server
        .enable_dmabuf(device, &[(argb, 0)], &[], None)
        .unwrap();
    let (server_stream, client_stream) = UnixStream::pair().unwrap();
    let shared = server.client_shared();
    let thread = std::thread::spawn(move || serve_client(server_stream, 31, false, shared));
    let mut client = Connection::from_stream(client_stream).unwrap();
    client.send(1, 1, Arguments::new().new_id(2)).unwrap();
    let mut globals = HashMap::new();
    let extra =
        GPU_GLOBALS + usize::from(crystal_sys::drm::SyncobjDevice::open_device(device).is_ok());
    for _ in 0..PUBLIC_GLOBALS + extra {
        let message = client.receive().unwrap();
        let mut reader = Reader::new(&message.body);
        let name = reader.uint().unwrap();
        let interface = reader.string().unwrap().to_owned();
        globals.insert(interface, (name, reader.uint().unwrap()));
    }
    assert_eq!(globals["zwp_linux_dmabuf_v1"].1, 6);
    let args = Arguments::new()
        .uint(globals["zwp_linux_dmabuf_v1"].0)
        .string("zwp_linux_dmabuf_v1")
        .uint(6)
        .new_id(4);
    client.send(2, 0, args).unwrap();
    client.register_fd_event(5, 1, 1);
    client.send(4, 2, Arguments::new().new_id(5)).unwrap();
    let events: Vec<Message> = (0..6).map(|_| client.receive().unwrap()).collect();
    let opcodes: Vec<u16> = events.iter().map(|event| event.opcode).collect();
    assert_eq!(opcodes, [1, 4, 5, 6, 3, 0]);
    assert_eq!(Reader::new(&events[3].body).uint().unwrap(), 2);
    // A sampling device that is not a dev_t is a protocol error.
    client.send(4, 1, Arguments::new().new_id(6)).unwrap();
    client
        .send(6, 4, Arguments::new().array(&device.to_ne_bytes()))
        .unwrap();
    client
        .send(6, 4, Arguments::new().array(&[1, 2, 3]))
        .unwrap();
    assert!(thread.join().unwrap().is_err());
}

#[test]
fn color_management_v3_and_software_rendering_capabilities() {
    let (mut client, globals, _, _, _, thread) = color_client(true);
    color_bind(&mut client, &globals, "wp_color_manager_v1", 3, 3);
    let (features, tfs, _) = color_capabilities(&mut client, 3);
    assert_eq!(features, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    // The ambiguous sRGB transfer function is replaced by compound_power_2_4 from version 2.
    assert_eq!(tfs, vec![2, 14, 1, 5, 11, 13]);
    color_bind(&mut client, &globals, "wl_output", 4, 5);
    // The output's description: ready2, and gamma 2.2 in its information.
    client
        .send(3, 1, Arguments::new().new_id(8).object(5))
        .unwrap();
    client.send(8, 1, Arguments::new().new_id(9)).unwrap();
    let events = color_sync(&mut client, 101);
    let ready = events.iter().find(|m| m.sender_id == 9).unwrap();
    assert_eq!(ready.opcode, 2);
    let mut identity = Reader::new(&ready.body);
    assert_eq!(identity.uint().unwrap(), 0);
    assert_ne!(identity.uint().unwrap(), 0);
    client.send(9, 1, Arguments::new().new_id(10)).unwrap();
    let info = color_sync(&mut client, 102);
    let tf = info
        .iter()
        .find(|m| m.sender_id == 10 && m.opcode == 5)
        .unwrap();
    assert_eq!(Reader::new(&tf.body).uint().unwrap(), 2);
    // Windows-BT.2100.
    client.send(3, 8, Arguments::new().new_id(11)).unwrap();
    let events = color_sync(&mut client, 103);
    assert!(events.iter().any(|m| (m.sender_id, m.opcode) == (11, 2)));
    // No object is an image description reference.
    client
        .send(3, 7, Arguments::new().new_id(12).object(11))
        .unwrap();
    color_disconnected(&mut client, 104);
    drop(client);
    let _ = thread.join();

    // Software rendering offers only sRGB, omits frog, and rejects PQ / scRGB.
    let (mut client, globals, _, _, _, thread) = color_client(false);
    assert!(!globals.contains_key("frog_color_management_factory_v1"));
    color_bind(&mut client, &globals, "wp_color_manager_v1", 1, 3);
    let (features, tfs, primaries) = color_capabilities(&mut client, 3);
    assert_eq!(features, vec![1, 4, 5]);
    assert_eq!(tfs, vec![9, 2]);
    assert_eq!(primaries, vec![1]);
    client.send(3, 5, Arguments::new().new_id(4)).unwrap();
    client.send(4, 1, Arguments::new().uint(11)).unwrap();
    color_disconnected(&mut client, 5);
    drop(client);
    let _ = thread.join();
}

#[test]
fn gamescope_wp_color_management_scrgb_hlg_power_and_custom_primaries() {
    let (mut client, globals, surfaces, _, _, thread) = color_client(true);
    assert!(globals.contains_key("frog_color_management_factory_v1"));
    color_bind(&mut client, &globals, "wp_color_manager_v1", 3, 3);
    let (features, tfs, primaries) = color_capabilities(&mut client, 3);
    // Every capability Gamescope's Wayland backend requires for HDR.
    for required in [1, 2, 3, 4, 5, 6, 7, 8] {
        assert!(features.contains(&required), "missing feature {required}");
    }
    assert!(tfs.contains(&11) && tfs.contains(&13) && tfs.contains(&14));
    assert!(primaries.contains(&1) && primaries.contains(&6));

    color_bind(&mut client, &globals, "wl_compositor", 6, 4);
    color_bind(&mut client, &globals, "wl_shm", 1, 6);
    client.send(4, 0, Arguments::new().new_id(7)).unwrap();
    client
        .send(3, 2, Arguments::new().new_id(8).object(7))
        .unwrap();
    let mut file = memfd().unwrap();
    file.write_all(&[0x80; 4 * 4]).unwrap();
    client
        .send_fd(6, 0, Arguments::new().new_id(9).int(16), file.as_fd())
        .unwrap();
    client
        .send(
            9,
            0,
            Arguments::new()
                .new_id(10)
                .int(0)
                .int(2)
                .int(2)
                .int(8)
                .uint(0),
        )
        .unwrap();
    client
        .send(7, 1, Arguments::new().object(10).int(0).int(0))
        .unwrap();

    // create_windows_scrgb -> Transfer::WindowsScrgb.
    client.send(3, 6, Arguments::new().new_id(11)).unwrap();
    client
        .send(8, 1, Arguments::new().object(11).uint(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    let events = color_sync(&mut client, 100);
    assert!(events.iter().any(|m| (m.sender_id, m.opcode) == (11, 2)));
    assert_eq!(
        surfaces.locked()[0].color,
        Some(crate::desktop::SurfaceColor {
            transfer: crate::desktop::Transfer::WindowsScrgb,
            primaries: crate::desktop::ColorPrimaries::Srgb,
            max_nits: 1000,
            reference_nits: 80,
        })
    );

    // Parametric custom primaries (near BT.2020) + HLG transfer.
    client.send(3, 5, Arguments::new().new_id(12)).unwrap();
    client.send(12, 1, Arguments::new().uint(13)).unwrap();
    client
        .send(
            12,
            4,
            Arguments::new()
                .int(708_000)
                .int(292_000)
                .int(170_000)
                .int(797_000)
                .int(131_000)
                .int(46_000)
                .int(312_700)
                .int(329_000),
        )
        .unwrap();
    client.send(12, 0, Arguments::new().new_id(13)).unwrap();
    client
        .send(8, 1, Arguments::new().object(13).uint(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    color_sync(&mut client, 101);
    assert_eq!(
        surfaces.locked()[0].color,
        Some(crate::desktop::SurfaceColor {
            transfer: crate::desktop::Transfer::Hlg,
            primaries: crate::desktop::ColorPrimaries::Bt2020,
            max_nits: 1000,
            reference_nits: 0,
        })
    );

    // Parametric pure power curve (gamma 2.2 = 22000) + Display P3.
    client.send(3, 5, Arguments::new().new_id(14)).unwrap();
    client.send(14, 2, Arguments::new().uint(22_000)).unwrap();
    client.send(14, 3, Arguments::new().uint(9)).unwrap();
    client.send(14, 0, Arguments::new().new_id(15)).unwrap();
    client
        .send(8, 1, Arguments::new().object(15).uint(0))
        .unwrap();
    client.send(7, 6, Arguments::new()).unwrap();
    color_sync(&mut client, 102);
    assert_eq!(
        surfaces.locked()[0].color,
        Some(crate::desktop::SurfaceColor {
            transfer: crate::desktop::Transfer::Power(22_000),
            primaries: crate::desktop::ColorPrimaries::DisplayP3,
            max_nits: 0,
            reference_nits: 0,
        })
    );

    // Degenerate custom primaries fail gracefully with `failed(unsupported)`.
    client.send(3, 5, Arguments::new().new_id(16)).unwrap();
    client.send(16, 1, Arguments::new().uint(2)).unwrap();
    client
        .send(
            16,
            4,
            Arguments::new()
                .int(0)
                .int(0)
                .int(0)
                .int(0)
                .int(0)
                .int(0)
                .int(312_700)
                .int(329_000),
        )
        .unwrap();
    client.send(16, 0, Arguments::new().new_id(17)).unwrap();
    let events = color_sync(&mut client, 103);
    let failed = events
        .iter()
        .find(|m| m.sender_id == 17 && m.opcode == 0)
        .expect("degenerate primaries send failed");
    assert_eq!(Reader::new(&failed.body).uint().unwrap(), 1);

    drop(client);
    let _ = thread.join();
}

#[test]
fn fp16_dmabuf_accepts_eight_byte_stride_and_rejects_four_byte_stride() {
    let ab4h = crystal_sys::gpu::Format::Abgr16161616f.fourcc();
    let xb4h = crystal_sys::gpu::Format::Xbgr16161616f.fourcc();
    assert_eq!(
        crystal_sys::gpu::Format::from_fourcc(ab4h),
        Some(crystal_sys::gpu::Format::Abgr16161616f)
    );
    assert_eq!(
        crystal_sys::gpu::Format::from_fourcc(xb4h),
        Some(crystal_sys::gpu::Format::Xbgr16161616f)
    );
    assert!(crystal_sys::gpu::Format::Xbgr16161616f.opaque());
    assert!(!crystal_sys::gpu::Format::Abgr16161616f.opaque());

    let support = DmabufSupport {
        main_device: 0,
        formats: vec![(ab4h, 0)],
        scanout: Vec::new(),
        table: memfd().unwrap(),
        syncobj: None,
    };
    let make_plane = |stride: u32, size: usize| {
        let mut file = memfd().unwrap();
        file.write_all(&vec![0u8; size]).unwrap();
        DmabufPlane {
            fd: file.into(),
            offset: 0,
            stride,
            modifier: 0,
        }
    };
    // 4x2 FP16 needs stride >= 32 bytes; 16 bytes (width * 4) must be rejected.
    let too_small =
        dispatch::client_dmabuf_for_test(&support, vec![make_plane(16, 64)], 4, 2, ab4h);
    assert!(too_small.is_err(), "FP16 buffer with 4 bpp stride rejected");
    let valid = dispatch::client_dmabuf_for_test(&support, vec![make_plane(32, 64)], 4, 2, ab4h);
    assert!(valid.is_ok(), "FP16 buffer with 8 bpp stride accepted");
}

/// The shell and the Lattice desktop live all session and never reuse
/// object ids, so what is kept per surface must go with the surface.
#[test]
fn destroying_a_surface_forgets_its_offset_and_shell_position() {
    let (server_stream, _client_stream) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_stream(server_stream).unwrap();
    let mut objects = HashMap::from([
        (1, Object::Display),
        (
            5,
            Object::Surface {
                attached: None,
                role: None,
                frame_callbacks: Vec::new(),
                glass_regions: Vec::new(),
                glass_dirty: false,
                buffer_scale: 1,
                pending_buffer_scale: 1,
                damage: None,
                surface_damage: None,
                version: 6,
            },
        ),
    ]);
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
    let input = Arc::new(Mutex::new(InputHub::default()));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let mut context = ClientContext {
        client_id: 10,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_key_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        last_output_size: (800u64 << 32) | 600,
        last_physical_output_size: (800u64 << 32) | 600,
        last_output_scale_120: 120,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::new(AtomicU32::new(120)),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0000,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
    };
    context.surface_offsets.insert(5, (4, 8));
    context.surface_offsets.insert(6, (1, 2));
    context.shell_positions.insert(5, (10, 20));
    context.shell_positions.insert(6, (30, 40));
    let destroy = Message {
        sender_id: 5,
        opcode: 0,
        body: Vec::new(),
        fds: Default::default(),
    };
    dispatch(&mut connection, &mut objects, destroy, &mut context).unwrap();
    assert!(!objects.contains_key(&5));
    assert_eq!(context.surface_offsets, HashMap::from([(6, (1, 2))]));
    assert_eq!(context.shell_positions, HashMap::from([(6, (30, 40))]));
}

/// A client that leaves while asking for attention or holding a capture
/// leaves nothing behind: attention is capped, so stale entries would
/// crowd out every later request.
#[test]
fn a_disconnected_client_leaves_no_attention_or_captures() {
    let mut hub = InputHub::default();
    hub.attention.extend([(7, 3), (7, 4), (8, 3)]);
    for client in [7, 8] {
        hub.capture_requests.push_back(CaptureRequest {
            client,
            id: 1,
            flags: 0,
            fd: memfd().unwrap().into(),
        });
        hub.capture_results.push_back((client, 2, 0, 0, 0));
    }
    forget_input(&mut hub, 7);
    assert_eq!(hub.attention, HashSet::from([(8, 3)]));
    assert_eq!(
        hub.capture_requests
            .iter()
            .map(|request| request.client)
            .collect::<Vec<_>>(),
        [8]
    );
    assert_eq!(hub.capture_results, VecDeque::from([(8, 2, 0, 0, 0)]));
}

#[test]
fn shell_request_queues_are_capped() {
    let mut hub = InputHub::default();
    for index in 0..100 {
        hub.request_panel(protocol::PANEL_CLOSE);
        hub.request_window_menu((1, 2, index, 0));
    }
    assert_eq!(hub.panel_requests.len(), MAX_PANEL_REQUESTS);
    assert_eq!(hub.window_menu_requests.len(), MAX_WINDOW_MENU_REQUESTS);
    // The first requests are kept, as for the other queues.
    assert_eq!(hub.window_menu_requests.front(), Some(&(1, 2, 0, 0)));
}

/// The window menu's Activate restores a minimized window, as the shell's
/// activate request does.
#[test]
fn window_menu_activate_restores_a_minimized_window() {
    let window = |id: u32| SurfaceSnapshot {
        client_id: 5,
        argb: false,
        ..shell_surface(
            id,
            SurfaceKind::Application,
            Rect {
                x: 100,
                y: 100,
                width: 40,
                height: 40,
            },
            vec![0xff00_0000; 1600],
        )
    };
    let server = test_server(vec![window(1), window(2)]);
    server.set_animations_enabled(false);
    assert!(server.window_action(5, 1, WindowAction::Minimize));
    assert!(server.surfaces.locked().iter().any(|s| s.minimized));
    assert!(server.window_action(5, 1, WindowAction::Activate));
    let surfaces = server.surfaces.locked();
    let restored = surfaces.iter().find(|s| s.surface_id == 1).unwrap();
    assert!(!restored.minimized);
    let hub = server.input.locked();
    assert!(!hub.wm.window((5, 1)).unwrap().minimized);
    assert_eq!(hub.keyboard_focus, Some((5, 1)));
}

#[test]
fn ext_srgb_hdr_luminance_and_opaque_region_and_dmabuf_viewport() {
    use crate::desktop::{ColorPrimaries, SurfaceColor, Transfer};
    // Standard SDR sRGB (reference == max == 80) stays identity.
    let sdr = SurfaceColor {
        transfer: Transfer::Srgb,
        primaries: ColorPrimaries::Srgb,
        max_nits: 80,
        reference_nits: 80,
    };
    assert!(sdr.is_srgb());
    // Extended sRGB with HDR headroom (max > reference) must not be dropped.
    let hdr_srgb = SurfaceColor {
        transfer: Transfer::Srgb,
        primaries: ColorPrimaries::Srgb,
        max_nits: 486,
        reference_nits: 203,
    };
    assert!(!hdr_srgb.is_srgb());

    // A padded dma-buf cropped with `wp_viewport.set_source` and declared
    // opaque with `wl_surface.set_opaque_region` keeps its native source
    // pixel dimensions and clears `argb`.
    let dmabuf_format = crystal_sys::gpu::Format::Abgr16161616f;
    let dmabuf = crystal_sys::gpu::Dmabuf {
        width: 3840,
        height: 2180,
        format: dmabuf_format,
        modifier: 0,
        planes: Vec::new(),
    };
    let mut objects = HashMap::new();
    objects.insert(
        7,
        Object::Surface {
            attached: Some(Some(15)),
            role: None,
            frame_callbacks: Vec::new(),
            glass_regions: Vec::new(),
            glass_dirty: false,
            buffer_scale: 1,
            pending_buffer_scale: 1,
            damage: None,
            surface_damage: None,
            version: 6,
        },
    );
    objects.insert(
        15,
        Object::DmabufBuffer(Arc::new(crate::desktop::ClientBuffer::new(dmabuf))),
    );
    objects.insert(
        16,
        Object::Viewport {
            surface: 7,
            source: Some((0, 0, 3840 * 256, 2160 * 256)),
            destination: Some((1920, 1080)),
        },
    );
    objects.insert(
        17,
        Object::Region {
            rectangles: vec![(0, 0, 1920, 1080)],
        },
    );
    let (server_stream, _client_stream) = UnixStream::pair().unwrap();
    let mut connection = Connection::from_stream(server_stream).unwrap();
    let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
    let presentation = Arc::new(AtomicU64::new(0));
    let output_size = Arc::new(AtomicU64::new((1920u64 << 32) | 1080));
    let input = Arc::new(Mutex::new(InputHub::default()));
    let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
    let bell = Arc::new(Bell::default());
    let theme = Arc::new(Mutex::new(ThemeHub::default()));
    let gpu = GpuShared::default();
    let scale = Arc::new(AtomicU32::new(240));
    let mut context = ClientContext {
        client_id: 10,
        shared: Arc::clone(&surfaces),
        serial: 1,
        last_pointer_button_serial: None,
        last_key_serial: None,
        last_contact_serial: None,
        touch_ids: Vec::new(),
        last_pointer_enter_serial: None,
        fifo: Default::default(),
        tablet: Default::default(),
        imports: 0,
        foreign_generation: 0,
        timestamp_objects: 0,
        last_output_size: (1920u64 << 32) | 1080,
        last_physical_output_size: (3840u64 << 32) | 2160,
        last_output_scale_120: 240,
        last_heads_generation: 0,
        announced_heads: Vec::new(),
        removed_globals: HashMap::new(),
        pending_callbacks: Vec::new(),
        presentation: Arc::clone(&presentation),
        presentation_version: 0,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: Arc::clone(&output_size),
        physical_output_size: Arc::clone(&output_size),
        output_scale_120: Arc::clone(&scale),
        input: Arc::clone(&input),
        clipboard: Arc::clone(&clipboard),
        bell: Arc::clone(&bell),
        theme: Arc::clone(&theme),
        next_server_id: 0xff00_0000,
        trusted_shell: false,
        capture_client: false,
        shell_positions: HashMap::new(),
        gpu: gpu.clone(),
        a11y: A11yConn::new(Arc::default()),
        security_context: None,
        shared_state: None,
        surface_index: Default::default(),
        wake_peers: false,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        held_release: None,
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        spare_pixels: HashMap::new(),
        idle_windows: Default::default(),
        held_input: Default::default(),
        pointer_surface: None,
        cursor_images: HashMap::new(),
        pending_offsets: HashMap::new(),
        pending_transforms: HashMap::new(),
        buffer_transforms: HashMap::new(),
        pending_release_callbacks: HashMap::new(),
        shown_release_callbacks: HashMap::new(),
        release_callback_queue: Vec::new(),
        cached_commits: HashMap::new(),
        subsurface_stacks: HashMap::new(),
        pending_stacks: HashMap::new(),
        on_output: HashSet::new(),
        output_changes: Vec::new(),
        surface_outputs: HashMap::new(),
        surface_scales: HashMap::new(),
        surface_heads: HashMap::new(),
        outputs_dirty: false,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
    };
    context.surface_index.viewports.insert(7, 16);
    context
        .surface_index
        .pending_opaque
        .insert(7, Some(Arc::from([(0, 0, 1920, 1080)])));
    super::commit::commit_surface(&mut connection, &mut objects, 7, &mut context).unwrap();
    let surfaces = context.shared.locked();
    let committed = surfaces.iter().find(|s| s.surface_id == 7).unwrap();
    assert_eq!((committed.width, committed.height), (1920, 1080));
    assert_eq!(committed.buffer_size, (3840, 2160));
    assert_eq!(committed.source_offset, (0, 0));
    assert!(!committed.argb, "full-surface opaque_region clears argb");
}
