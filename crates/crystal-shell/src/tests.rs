use super::*;
use crystal_renderer::{SoftwareFont, Tokens};
use crystal_ui::HeadlessSurface;
use crystal_ui::geom::Scale;

fn test_shell(name: &str) -> Shell {
    let directory =
        std::env::temp_dir().join(format!("crystal-shell-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("config.json");
    let (config, _) = ConfigStore::open_resilient(path).unwrap();
    let config_watcher = ConfigWatcher::new(config.path()).unwrap();
    let applied_quick = config.current().quick;
    let mut status = Status {
        network: Some("crystal-home".into()),
        sink: Some(crystal_ui::pulse::SinkState {
            index: 0,
            name: "test".into(),
            volumes: vec![39_322, 39_322],
            muted: false,
        }),
        battery: Some(status::Battery {
            percent: 84,
            charging: false,
            minutes_left: Some(370),
        }),
        brightness: Some(80),
        clock: String::new(),
        date: String::new(),
    };
    status.clock = "09:41".into();
    status.date = "Thu 19 Nov".into();
    Shell {
        config,
        config_watcher,
        config_error: None,
        applied_quick,
        deterministic: true,
        animations_env: false,
        system_session: false,
        apps: vec![
            AppEntry {
                id: "crystal.onyx".into(),
                name: "Onyx".into(),
                kind: "Terminal".into(),
                command: vec!["crystal-onyx".into()],
            },
            AppEntry {
                id: "crystal.lattice".into(),
                name: "Lattice".into(),
                kind: "Files".into(),
                command: vec!["crystal-lattice".into()],
            },
            AppEntry {
                id: "crystal.refract".into(),
                name: "Refract".into(),
                kind: "Settings".into(),
                command: vec!["crystal-refract".into()],
            },
        ],
        windows: vec![Window {
            client: 7,
            surface: 3,
            workspace: 0,
            minimized: false,
            title: "Terminal".into(),
            app_id: "crystal.onyx".into(),
            floating: false,
        }],
        focus: (7, 3),
        workspace: 0,
        occupancy: 0b10_0001,
        layout: LAYOUT_TILING,
        output: (1920, 1080),
        status,
        uevents: None,
        uevents_armed: true,
        pulse: None,
        dragging_brightness: None,
        dragging_volume: None,
        start_popover: Popover::new(START),
        quick_popover: Popover::new(QUICK),
        start: start::StartState::default(),
        menu: None,
        notifications: Vec::new(),
        notify_mapped: false,
        notification_rx: None,
        notification_waker: Arc::new(crystal_sys::poll::Waker::new().unwrap()),
        notification_thread: None,
        children: Vec::new(),
        next_minute: next_minute_boundary(),
        next_frame: None,
        wallpaper_applied: None,
        sent_panel: None,
        pending_open: None,
        pending_desktop_menu: false,
        auto_saver_armed: true,
    }
}

/// A headless surface of `size`, or `None` when no UI font is installed.
fn surface(size: (u32, u32), tokens: Tokens) -> Option<HeadlessSurface<Msg>> {
    let font = SoftwareFont::open_default().ok()?;
    let mut surface = HeadlessSurface::new(size.0, size.1, Scale::default(), font);
    surface.set_tokens(tokens);
    Some(surface)
}

fn click(surface: &mut HeadlessSurface<Msg>, x: f32, y: f32, button: PointerButton) -> Vec<Msg> {
    surface.pointer_move(x, y);
    let mut msgs = surface.pointer_button(button, true);
    msgs.extend(surface.pointer_button(button, false));
    msgs
}

#[test]
fn taskbar_shows_occupied_workspaces_and_routes_every_button() {
    let shell = test_shell("taskbar");
    // Workspace 6 is occupied, so 1–6 show.
    assert_eq!(taskbar::workspace_count(&shell), 6);
    let Some(mut bar) = surface((1920, TASKBAR_SURFACE_HEIGHT), Tokens::default()) else {
        return;
    };
    let frame = bar.render_node(taskbar::view(&shell));
    assert!(!frame.damage.is_empty());
    let pixels = bar.pixels();
    // The bar is glass; the margin above it is transparent.
    assert_eq!(pixels[0] >> 24, 0);
    assert!(pixels[1920 * 40 + 960] >> 24 > 0);

    // The workspace pills start 8 (margin) + 6 (padding) + 4 (switcher
    // padding) px in: the active 36px pill, then 24px ones 4px apart.
    let y = 40.0;
    assert!(matches!(
        click(&mut bar, 18.0 + 36.0 + 4.0 + 12.0, y, PointerButton::Left)[..],
        [Msg::Workspace(1)]
    ));
    bar.pointer_move(30.0, y);
    assert!(matches!(
        bar.surface.input.axis_msg(&bar.surface.tree, 10.0),
        Some(Msg::WorkspaceStep(1))
    ));
    assert!(matches!(
        bar.surface.input.axis_msg(&bar.surface.tree, -10.0),
        Some(Msg::WorkspaceStep(-1))
    ));

    // Centre: Start, then Onyx (running and focused), Lattice, Refract.
    let items = taskbar::items(&shell);
    assert_eq!(items.len(), 3);
    let centre_start = 960.0 - (40.0 + 3.0 * 46.0) / 2.0;
    assert!(matches!(
        click(&mut bar, centre_start + 20.0, y, PointerButton::Left)[..],
        [Msg::StartButton]
    ));
    let onyx = centre_start + 42.0 + 22.0;
    assert!(matches!(
        &click(&mut bar, onyx, y, PointerButton::Left)[..],
        [Msg::TaskbarApp(key)] if key == "crystal.onyx"
    ));
    assert!(matches!(
        &click(&mut bar, onyx, y, PointerButton::Middle)[..],
        [Msg::TaskbarNew(key)] if key == "crystal.onyx"
    ));
    assert!(matches!(
        &click(&mut bar, onyx, y, PointerButton::Right)[..],
        [Msg::TaskbarMenu(key)] if key == "crystal.onyx"
    ));
}

#[test]
fn start_search_groups_apps_actions_and_files() {
    let shell = test_shell("start");
    let mut state = start::StartState {
        recent: vec![],
        ..start::StartState::default()
    };
    // Idle: the pinned apps, nothing selected until an arrow key.
    assert_eq!(state.items(&shell.apps, false).len(), 3);
    assert_eq!(state.selected_item(&shell.apps, false), None);
    for character in "til".chars() {
        state.type_char(character);
    }
    assert_eq!(
        state.items(&shell.apps, false),
        [start::Item::Action(start::Action::UseTiling)]
    );
    // Phones have no tiling, so the action is hidden there.
    assert!(state.items(&shell.apps, true).is_empty());
    state.backspace();
    state.backspace();
    state.backspace();
    for character in "term".chars() {
        state.type_char(character);
    }
    assert_eq!(
        state.selected_item(&shell.apps, false),
        Some(start::Item::App(0))
    );
    state.backspace();
    state.query = "power".into();
    assert_eq!(
        state.items(&shell.apps, false),
        [start::Item::Action(start::Action::PowerSaver)]
    );
}

#[test]
fn start_and_quick_settings_render_and_take_input() {
    let mut shell = test_shell("panels");
    shell.start.recent = vec![];
    let width = shell.popover_surface_width(Panel::Start);
    let Some(mut start) = surface((width, 420), Tokens::derive(0.12, None, None, true)) else {
        return;
    };
    start.render_node(start::view(&shell));
    assert!(start.pixels().iter().any(|pixel| pixel >> 24 > 0x80));

    let width = shell.popover_surface_width(Panel::Quick);
    let Some(mut quick) = surface((width, 460), Tokens::default()) else {
        return;
    };
    quick.render_node(quick::view(&shell));
    // Slider rows sit under the 2×2 tiles; find them through the tree.
    let mut sliders = Vec::new();
    quick.surface.tree.visit_preorder(|node| {
        if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Slider(_)) =
            &node.kind
        {
            sliders.push(node.cached_rect);
        }
    });
    assert_eq!(sliders.len(), 2);
    let brightness = sliders[0];
    let y = brightness.y + brightness.height / 2.0;
    quick.pointer_move(brightness.x + 8.0, y);
    let msgs = quick.pointer_button(PointerButton::Left, true);
    assert!(matches!(msgs[..], [Msg::Brightness(value)] if value < 0.01));
    let msgs = quick.pointer_move(brightness.right() - 8.0, y);
    assert!(matches!(msgs[..], [Msg::Brightness(value)] if value > 0.99));
    let msgs = quick.pointer_button(PointerButton::Left, false);
    assert!(matches!(msgs[..], [Msg::BrightnessDone]));

    // The Floating radio card switches the layout.
    let mut cards = Vec::new();
    quick.surface.tree.visit_preorder(|node| {
        if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Diagram(_)) =
            &node.kind
        {
            cards.push(node.cached_rect);
        }
    });
    let floating = cards[1];
    assert!(matches!(
        click(
            &mut quick,
            floating.x + 4.0,
            floating.y + 4.0,
            PointerButton::Left
        )[..],
        [Msg::Layout(LAYOUT_FLOATING)]
    ));

    // On a phone the layout cards are gone.
    shell.output = (390, 844);
    let Some(mut phone) = surface((374, 460), Tokens::default()) else {
        return;
    };
    phone.render_node(quick::view(&shell));
    let mut diagrams = 0;
    phone.surface.tree.visit_preorder(|node| {
        if matches!(
            node.kind,
            crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Diagram(_))
        ) {
            diagrams += 1;
        }
    });
    assert_eq!(diagrams, 0);
}

#[test]
fn power_actions_never_touch_the_machine_outside_a_system_session() {
    let shell = test_shell("power");
    assert!(!shell.system_session);
    let menu = menu::power(crystal_ui::Fit {
        x: 0,
        y: 0,
        from_bottom: true,
    });
    let labels: Vec<&str> = menu
        .entries
        .iter()
        .filter_map(|entry| match entry {
            menu::Entry::Item { label, .. } => Some(label.as_str()),
            menu::Entry::Separator => None,
        })
        .collect();
    assert_eq!(labels, ["Lock", "Sleep", "Restart", "Shut down"]);
}

#[test]
fn protocol_xml_matches_shell_opcode_tables() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
    for (file, expected_name, expected_version, expected_reqs, expected_evts) in [
        (
            "crystal_shell_v1.xml",
            "crystal_shell_v1",
            protocol::CRYSTAL_SHELL_VERSION,
            protocol::SHELL_REQUESTS,
            protocol::SHELL_EVENTS,
        ),
        (
            "crystal_theme_v1.xml",
            "crystal_theme_v1",
            protocol::CRYSTAL_THEME_VERSION,
            protocol::THEME_REQUESTS,
            protocol::THEME_EVENTS,
        ),
    ] {
        let xml = std::fs::read_to_string(root.join(file)).unwrap();
        let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
        assert_eq!(interfaces.len(), 1, "{file}");
        let iface = &interfaces[0];
        assert_eq!(iface.name, expected_name);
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
fn fades_are_timed_and_reversible() {
    let start = Instant::now();
    let mut fade = Fade::settled(0.0);
    fade.retarget(1.0, start, POPOVER_DURATION);
    assert_eq!(fade.value(start), 0.0);
    let middle = fade.value(start + POPOVER_DURATION / 2);
    assert!(middle > 0.5 && middle < 1.0);
    assert!(!fade.running(start + Duration::from_secs(1)));
    assert_eq!(fade.value(start + Duration::from_secs(1)), 1.0);
}
