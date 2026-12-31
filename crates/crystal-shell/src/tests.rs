use super::*;
use crystal_renderer::{SoftwareFont, Tokens};
use crystal_ui::HeadlessSurface;
use crystal_ui::geom::Scale;

fn test_shell(name: &str) -> Shell {
    let directory =
        std::env::temp_dir().join(format!("crystal-shell-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("config.json");
    let (mut config, _) = Settings::open_at(path).unwrap();
    // Tests run without animations unless they turn them on.
    let mut still = config.current().clone();
    still.animations = false;
    config.save(still).unwrap();
    let applied_quick = config.current().quick;
    let mut status = Status {
        network: Some("crystal-home".into()),
        sink: Some(crystal_ui::pulse::SinkState {
            index: 0,
            name: "test".into(),
            volumes: vec![39_322, 39_322],
            muted: false,
        }),
        battery: Some(crystal_sys::power::Battery {
            percent: 84,
            charging: false,
            minutes_left: Some(370),
            health_percent: Some(96),
            cycle_count: None,
        }),
        brightness: Some(80),
        clock: String::new(),
        date: String::new(),
    };
    status.clock = "09:41".into();
    status.date = "Thu 19 Nov".into();
    Shell {
        portal: None,
        end_session: None,
        end_check: None,
        today: None,
        alarm_rang: None,
        media: None,
        polkit: None,
        polkit_modal: None,
        portal_dialog: None,
        agent_prompts: std::collections::VecDeque::new(),
        modal_mapped: false,
        portal_notif_ids: HashMap::new(),
        next_portal_notif_id: 0x8000_0000,
        theme_tokens: None,
        exported_look: None,
        config,
        apps_watcher: None,
        config_error: None,
        applied_quick,
        applied_environment: None,
        deterministic: true,
        system_session: false,
        a11y_reading: 0,
        apps_omitted: 0,
        apps: vec![
            AppEntry {
                id: "crystal.onyx".into(),
                name: "Onyx".into(),
                kind: "Terminal".into(),
                command: vec!["crystal-onyx".into()],
                icon: None,
                terminal: false,
                working_dir: None,
            },
            AppEntry {
                id: "crystal.lattice".into(),
                name: "Lattice".into(),
                kind: "Files".into(),
                command: vec!["crystal-lattice".into()],
                icon: None,
                terminal: false,
                working_dir: None,
            },
            AppEntry {
                id: "crystal.refract".into(),
                name: "Refract".into(),
                kind: "Settings".into(),
                command: vec!["crystal-refract".into()],
                icon: None,
                terminal: false,
                working_dir: None,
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
            maximized: false,
            fullscreen: false,
            pid: 0,
        }],
        logos: std::collections::HashMap::new(),
        logo_files: std::collections::HashMap::new(),
        window_icons: std::collections::HashMap::new(),
        window_flags: std::collections::HashMap::new(),
        process_origins: std::collections::HashMap::new(),
        focus: (7, 3),
        workspace: 0,
        occupancy: 0b10_0001,
        layout: Layout::Tiling,
        phone: PhoneMode::Off,
        phone_initialized: false,
        status_strip_mapped: false,
        dock_fade: Tween::settled(1.0),
        dock_y: None,
        output: (1920, 1080),
        screens: Vec::new(),
        focused_screen: 0,
        panel_screen: 0,
        mapped_screen_bars: 1,
        status,
        radios: None,
        locator: crate::location::Locator::default(),
        tray: None,
        route_status: None,
        uevents: None,
        uevents_rearm_at: None,
        last_power_uevent: None,
        pulse: None,
        taskbar_drag: None,
        swallow_taskbar_click: false,
        taskbar_slides: HashMap::new(),
        taskbar_hover: None,
        taskbar_magnify: HashMap::new(),
        taskbar_magnify_animating: false,
        dragging_brightness: None,
        dragging_volume: None,
        levels: crate::levels::Levels::new(false),
        start_popover: Popover::new(START),
        quick_popover: Popover::new(QUICK),
        centre_popover: Popover::new(CENTRE),
        usage_popover: Popover::new(USAGE),
        clipboard_popover: Popover::new(CLIPBOARD),
        clipboard: crate::clipboard::ClipboardState::default(),
        usage: crate::usage::Usage::default(),
        start: start::StartState::default(),
        menu: None,
        notifications: Notifications::default(),
        banner_mapped: false,
        banner_fade: Tween::settled(0.0),
        osd: None,
        osd_mapped: false,
        osd_fade: Tween::settled(0.0),
        unsaved_volume: None,
        unsaved_brightness: None,
        notification_rx: None,
        notification_waker: Arc::new(crystal_sys::poll::Waker::new().unwrap()),
        notification_filter: Arc::new(crystal_ui::dbus::NotificationFilter::default()),
        notification_service: None,
        notification_outbox: None,
        history_saved: None,
        save_history: false,
        lock_info_sent: None,
        children: Vec::new(),
        crashes: crate::crash::Crashes::default(),
        // The minute tick re-reads the host's battery and backlight (a low
        // host battery posts a warning and turns on Power saver), so a test
        // whose deadlines pass a wall-clock minute would depend on the
        // machine and the time it runs. Tests that need the tick set it.
        next_minute: Instant::now() + Duration::from_secs(3600),
        next_frame: None,
        next_usage: None,
        usage_asleep: false,
        wallpaper_applied: None,
        scale: crystal_ui::geom::Scale::ONE,
        sent_panel: None,
        taskbar_keyboard: false,
        start_tabbed: false,
        pending_open: None,
        pending_desktop_menu: false,
        auto_saver_armed: true,
        auto_saver_off_armed: true,
        low_battery_armed: true,
        critical_shutdown_at: None,
        critical_shutdown_triggered: false,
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
fn taskbar_pins_follow_the_config_and_match_program_windows() {
    let mut shell = test_shell("taskbar-pins");
    let keys = |shell: &Shell| -> Vec<String> {
        taskbar::items(shell)
            .into_iter()
            .map(|item| item.key)
            .collect()
    };
    // Beryl is pinned by default but not installed in the test shell.
    assert_eq!(
        keys(&shell),
        ["crystal.onyx", "crystal.lattice", "crystal.refract"]
    );
    let directory = shell.config.path().parent().unwrap().to_path_buf();
    let program = directory.join("Obsidian-1.5.AppImage");
    std::fs::write(&program, b"\x7fELF").unwrap();
    let program = program.to_str().unwrap().to_owned();
    let missing = directory.join("Gone.AppImage");
    let mut config = shell.config.current().clone();
    config.taskbar_pins = vec![
        "crystal.lattice".into(),
        program.clone(),
        missing.to_str().unwrap().into(),
        "not-installed".into(),
    ];
    shell.config.save(config).unwrap();
    // Missing files and unknown apps are skipped; Onyx's open window keeps
    // it on the bar after the pins.
    assert_eq!(
        keys(&shell),
        ["crystal.lattice", program.as_str(), "crystal.onyx"]
    );
    assert_eq!(
        taskbar::display_name(&shell, &program),
        "Obsidian-1.5.AppImage"
    );
    shell.windows.push(Window {
        client: 8,
        surface: 4,
        workspace: 0,
        minimized: false,
        title: "Vault".into(),
        app_id: "md.obsidian.Obsidian".into(),
        floating: false,
        maximized: false,
        fullscreen: false,
        pid: 0,
    });
    // The program's window joins its pin rather than adding an item.
    assert_eq!(
        keys(&shell),
        ["crystal.lattice", program.as_str(), "crystal.onyx"]
    );
    assert_eq!(shell.taskbar_windows(&program).len(), 1);
    let labels = |spec: crystal_ui::widgets::MenuSpec<menu::Action>| -> Vec<String> {
        spec.items
            .iter()
            .filter_map(|item| match item {
                crystal_ui::widgets::MenuItem::Action(action) => Some(action.label.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        labels(menu::taskbar_app(&shell, &program)),
        [
            "New window",
            "Unpin from taskbar",
            "Move left",
            "Close window"
        ]
    );
    assert_eq!(
        labels(menu::taskbar_app(&shell, "crystal.onyx")),
        ["New window", "Pin to taskbar", "Close window"]
    );

    // Flatpak pins (`flatpak:<id>`) and `$PATH` executables are also launchable
    // and pinnable, and running Flatpak windows match their pin.
    let fp_pin = "flatpak:org.mozilla.firefox";
    assert!(taskbar::launchable(&shell, fp_pin));
    assert_eq!(taskbar::display_name(&shell, fp_pin), "org.mozilla.firefox");
    assert!(taskbar::launchable(&shell, "sh"));
    let mut config = shell.config.current().clone();
    config.taskbar_pins.push(fp_pin.into());
    shell.config.save(config).unwrap();
    assert_eq!(taskbar::window_key(&shell, "org.mozilla.firefox"), fp_pin);
}

#[test]
fn window_icons_fill_in_for_apps_without_logos_and_leave_with_the_window() {
    use crystal_ui::widgets::AppIcon;
    let mut shell = test_shell("taskbar-window-icons");
    for (app_id, surface) in [("brave-browser", 4), ("no-logo", 5)] {
        shell.windows.push(Window {
            client: 8,
            surface,
            workspace: 0,
            minimized: false,
            title: app_id.into(),
            app_id: app_id.into(),
            floating: false,
            maximized: false,
            fullscreen: false,
            pid: 0,
        });
    }
    let logo = crystal_ui::appicon::AppLogo {
        width: 2,
        height: 2,
        pixels: vec![0xff11_2233; 4].into(),
    };
    shell
        .logos
        .insert("brave-browser".into(), Some(logo.clone()));
    shell.logos.insert("no-logo".into(), None);
    fn event(shell: &mut Shell, surface: u32, size: u32, pixels: &[u32]) {
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
        let body = crystal_wayland::Arguments::new()
            .uint(8)
            .uint(0)
            .uint(surface)
            .string("")
            .uint(size)
            .array(&bytes)
            .finish();
        shell.on_window_icon(&body).unwrap();
    }
    event(&mut shell, 4, 1, &[0xff00_ff00]);
    event(&mut shell, 5, 2, &[0xff44_5566; 4]);
    let items = taskbar::items(&shell);
    let icon = |key: &str| {
        items
            .iter()
            .find(|item| item.key == key)
            .unwrap()
            .icon
            .clone()
    };
    // The app's own logo wins; the window icon fills in for the other.
    assert_eq!(icon("brave-browser"), AppIcon::Logo(logo));
    assert!(matches!(icon("crystal.onyx"), AppIcon::Glyph(..)));
    match icon("no-logo") {
        AppIcon::Logo(window_logo) => {
            assert_eq!((window_logo.width, window_logo.height), (2, 2));
            assert_eq!(&*window_logo.pixels, &[0xff44_5566; 4]);
        }
        other => panic!("expected the window icon, got {other:?}"),
    }
    // An empty icon resets the window to its default.
    event(&mut shell, 5, 0, &[]);
    assert!(!shell.window_icons.contains_key(&(8, 5)));
    event(&mut shell, 5, 2, &[0xff44_5566; 4]);
    shell.windows.retain(|window| window.surface != 5);
    shell
        .window_icons
        .retain(|id, _| shell.windows.iter().any(|w| w.id() == *id));
    assert!(!shell.window_icons.contains_key(&(8, 5)));
}

#[test]
fn start_results_show_logos_and_closing_start_frees_theirs() {
    use crystal_ui::widgets::AppIcon;
    let mut shell = test_shell("start-logos");
    let logo = crystal_ui::appicon::AppLogo {
        width: 1,
        height: 1,
        pixels: vec![0xff00_00ff].into(),
    };
    shell.apps.push(AppEntry {
        id: "org.example.Paint".into(),
        name: "Paint".into(),
        kind: "App".into(),
        command: vec!["paint".into()],
        icon: Some("paint".into()),
        terminal: false,
        working_dir: None,
    });
    shell
        .logos
        .insert("org.example.Paint".into(), Some(logo.clone()));
    assert_eq!(
        taskbar::app_icon(&shell, "org.example.Paint"),
        AppIcon::Logo(logo)
    );
    // Start is closed and Paint has no window: trimming frees its logo.
    shell.trim_logos();
    assert!(shell.logos.is_empty());
}

#[test]
fn start_all_apps_and_pinned_third_party_apps_show_and_render_logos() {
    let mut shell = test_shell("start-all-apps");
    let logo = crystal_ui::appicon::AppLogo {
        width: 2,
        height: 2,
        pixels: vec![0xff10_80f0; 4].into(),
    };
    shell.apps.push(AppEntry {
        id: "brave-origin".into(),
        name: "Brave".into(),
        kind: "Web Browser".into(),
        command: vec!["brave-origin".into()],
        icon: Some("brave-origin".into()),
        terminal: false,
        working_dir: None,
    });
    shell
        .logos
        .insert("brave-origin".into(), Some(logo.clone()));

    // Idle Start lists built-ins; toggling All apps lists every installed app alphabetically.
    assert_eq!(shell.start_items().len(), 3);
    shell.start.all_apps = true;
    let all = shell.start_items();
    assert_eq!(all.len(), 4);
    assert_eq!(all[0], start::Item::App(3)); // "Brave" sorts first

    // Pinning Brave to the taskbar includes it in Start's Pinned grid and renders its logo.
    shell.start.all_apps = false;
    let mut cfg = shell.config.current().clone();
    cfg.taskbar_pins.push("brave-origin".into());
    shell.config.save(cfg).unwrap();
    assert!(shell.start_items().contains(&start::Item::App(3)));

    let width = shell.popover_surface_width(Panel::Start);
    if let Some(mut start_surf) = surface((width, 420), Tokens::derive(0.12, None, None, true)) {
        start_surf.render_node(start::view(&shell));
        let mut saw_logo = false;
        start_surf.surface.tree.visit_preorder(|node| {
            if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::AppLogo(_)) =
                &node.kind
            {
                saw_logo = true;
            }
        });
        assert!(
            saw_logo,
            "pinned third-party tile should render its AppLogo"
        );

        shell.start.all_apps = true;
        start_surf.render_node(start::view(&shell));
        let mut saw_all_apps_logo = false;
        start_surf.surface.tree.visit_preorder(|node| {
            if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::AppLogo(_)) =
                &node.kind
            {
                saw_all_apps_logo = true;
            }
        });
        assert!(saw_all_apps_logo, "All apps list should render AppLogo");
    }
}

#[test]
fn running_appimage_can_be_pinned_from_taskbar_and_keeps_its_logo() {
    use crystal_ui::widgets::AppIcon;
    let mut shell = test_shell("appimage-pin-logo");
    let directory = shell.config.path().parent().unwrap().to_path_buf();
    let appimage = directory.join("CoolTool-2.0.AppImage");
    std::fs::write(&appimage, b"\x7fELF").unwrap();
    let appimage_key = appimage.to_str().unwrap().to_owned();

    shell.process_origins.insert(
        4242,
        crystal_sys::process::ProcessOrigin {
            appimage: Some(appimage_key.clone()),
            appdir: None,
            flatpak_id: None,
            executable: None,
        },
    );
    shell.windows.push(Window {
        client: 9,
        surface: 11,
        workspace: 0,
        minimized: false,
        title: "CoolTool".into(),
        app_id: "cooltool".into(),
        floating: false,
        maximized: false,
        fullscreen: false,
        pid: 4242,
    });

    let logo = crystal_ui::appicon::AppLogo {
        width: 2,
        height: 2,
        pixels: vec![0xffaa_bbcc; 4].into(),
    };
    shell.window_icons.insert((9, 11), logo.clone());

    // Running AppImage resolves to its AppImage path, is launchable, and offers "Pin to taskbar".
    assert_eq!(
        taskbar::window_key_for(&shell, shell.windows.last().unwrap()),
        appimage_key
    );
    assert!(taskbar::launchable(&shell, &appimage_key));
    let labels: Vec<String> = menu::taskbar_app(&shell, &appimage_key)
        .items
        .into_iter()
        .filter_map(|item| match item {
            crystal_ui::widgets::MenuItem::Action(action) => Some(action.label),
            _ => None,
        })
        .collect();
    assert_eq!(labels, ["New window", "Pin to taskbar", "Close window"]);

    // Pinning captures the running window's logo and persists the pin.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.toggle_taskbar_pin(&appimage_key, &mut cx);
    assert!(shell.config.current().taskbar_pins.contains(&appimage_key));

    let pinned_icon = |shell: &Shell| {
        taskbar::items(shell)
            .into_iter()
            .find(|item| item.key == appimage_key)
            .unwrap()
            .icon
    };
    assert_eq!(pinned_icon(&shell), AppIcon::Logo(logo.clone()));

    // Closing the window and trimming logos keeps the pinned AppImage's logo.
    shell.windows.retain(|w| w.pid != 4242);
    shell.window_icons.clear();
    shell.process_origins.clear();
    shell.trim_logos();
    assert_eq!(pinned_icon(&shell), AppIcon::Logo(logo));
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
    // A pin also reports the press, so a drag can reorder it.
    assert!(matches!(
        &click(&mut bar, onyx, y, PointerButton::Left)[..],
        [
            Msg::TaskbarPress(press),
            Msg::TaskbarPointerDown(_),
            Msg::TaskbarDragEnd(_),
            Msg::TaskbarApp(key),
        ] if press == "crystal.onyx" && key == "crystal.onyx"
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
fn dragging_a_pin_reorders_the_taskbar() {
    let mut shell = test_shell("taskbar-reorder");
    let pins = taskbar::shown_pins(&shell);
    assert!(pins.len() >= 3, "{pins:?}");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::TaskbarPress(pins[0].clone()), &mut cx);
    shell.update(Msg::TaskbarPointerDown(Point::new(20.0, 20.0)), &mut cx);
    // A small wobble is still a click.
    assert!(matches!(
        shell.update(Msg::TaskbarDragMove(Point::new(26.0, 20.0)), &mut cx),
        Redraw::None
    ));
    // Two cells right: the app shows in the third slot while dragged.
    assert!(matches!(
        shell.update(Msg::TaskbarDragMove(Point::new(20.0 + 92.0, 20.0)), &mut cx),
        Redraw::View
    ));
    assert_eq!(taskbar::items(&shell)[2].key, pins[0]);
    // The dragged app follows the pointer; the two it passed slide left.
    let items = taskbar::items(&shell);
    let drawn = taskbar::drawn_positions(&shell, &items, Instant::now());
    assert_eq!(drawn[2], taskbar::slot_x(0) + 92.0);
    if shell.motion_policy().enabled() {
        assert!(shell.taskbar_slides.contains_key(&pins[1]));
        assert!(shell.taskbar_slides.contains_key(&pins[2]));
        assert!(!shell.taskbar_slides.contains_key(&pins[0]));
    }
    shell.update(Msg::TaskbarDragEnd(Point::new(20.0 + 92.0, 20.0)), &mut cx);
    assert_eq!(
        taskbar::shown_pins(&shell),
        [pins[1].clone(), pins[2].clone(), pins[0].clone()]
    );
    // The release's click does not launch or focus the app.
    assert!(matches!(
        shell.update(Msg::TaskbarApp(pins[0].clone()), &mut cx),
        Redraw::None
    ));
    assert!(!shell.swallow_taskbar_click);

    // The menu moves a pin one slot at a time, and only within the pins.
    let labels = |shell: &Shell, key: &str| {
        menu::taskbar_app(shell, key)
            .items
            .iter()
            .filter_map(|item| match item {
                crystal_ui::widgets::MenuItem::Action(action) => Some(action.label.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let first = labels(&shell, &pins[1]);
    assert!(first.iter().any(|label| label == "Move right"));
    assert!(!first.iter().any(|label| label == "Move left"));
    let last = labels(&shell, &pins[0]);
    assert!(last.iter().any(|label| label == "Move left"));
    assert!(!last.iter().any(|label| label == "Move right"));
    shell.move_taskbar_pin(&pins[0], 0);
    assert_eq!(taskbar::shown_pins(&shell)[0], pins[0]);

    // Hidden pins (app gone) keep their places.
    let all = vec![
        pins[0].clone(),
        "/nonexistent/gone.AppImage".to_owned(),
        pins[1].clone(),
    ];
    assert_eq!(
        taskbar::move_pin(&shell, &all, &pins[0], 1),
        Some(vec![
            "/nonexistent/gone.AppImage".to_owned(),
            pins[1].clone(),
            pins[0].clone(),
        ])
    );
    assert_eq!(taskbar::move_pin(&shell, &all, &pins[0], 0), None);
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
        [Msg::Layout(Layout::Floating)]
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

fn show(id: u32, app: &str, summary: &str) -> crystal_ui::dbus::NotificationEvent {
    crystal_ui::dbus::NotificationEvent::Show(Box::new(crystal_ui::dbus::IncomingNotification {
        id,
        app: app.into(),
        summary: summary.into(),
        body: "body".into(),
        ..Default::default()
    }))
}

fn labels(surface: &HeadlessSurface<Msg>) -> Vec<String> {
    let mut labels = Vec::new();
    surface.surface.tree.visit_preorder(|node| {
        if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Label(label)) =
            &node.kind
        {
            labels.push(label.text.clone());
        }
    });
    labels
}

#[test]
fn a_notification_burst_costs_one_banner_surface_and_no_frames() {
    let mut shell = test_shell("burst");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events((1..=20).map(|id| show(id, "Onyx", "Build")), &mut cx);
    assert_eq!(cx.opened(), [BANNER]);
    assert_eq!(shell.notifications.list.len(), 20);
    assert_eq!(shell.notifications.unread, 20);
    let banner = shell.notifications.banner.unwrap();
    assert_eq!(banner.id, 20);
    // Waiting costs one deadline and no animation frames.
    assert!(shell.next_frame.is_none());
    assert_eq!(
        shell.next_deadline(),
        banner.deadline.map(|d| d.min(shell.next_minute))
    );
    // The newest replaces the banner on the same surface.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events((21..=60).map(|id| show(id, "Onyx", "Build")), &mut cx);
    assert!(cx.opened().is_empty());
    assert_eq!(shell.notifications.banner.unwrap().id, 60);
    // History is bounded; the oldest went.
    assert_eq!(shell.notifications.list.len(), notify::MAX_HISTORY);
    assert_eq!(shell.notifications.list.back().unwrap().id, 11);
    assert_eq!(shell.notifications.unread, notify::MAX_HISTORY as u32);
    // Grouped by the discovered app.
    assert_eq!(shell.notifications.list[0].app, "crystal.onyx");
    assert_eq!(shell.notifications.list[0].app_name, "Onyx");
}

#[test]
fn hover_pauses_the_banner_and_its_deadline_sends_it_to_the_centre() {
    let mut shell = test_shell("deadline");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([show(1, "lattice", "Copy complete")], &mut cx);
    let deadline = shell.notifications.banner.unwrap().deadline.unwrap();
    assert!(deadline > Instant::now() + Duration::from_secs(4));

    shell.update(Msg::BannerHover(true), &mut UpdateCx::detached(BANNER));
    assert_eq!(shell.notifications.banner.unwrap().deadline, None);
    assert_eq!(shell.next_deadline(), Some(shell.next_minute));
    shell.update(Msg::BannerHover(false), &mut UpdateCx::detached(BANNER));
    let deadline = shell.notifications.banner.unwrap().deadline.unwrap();

    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_deadline(deadline, &mut cx);
    // Motion is off here, so the lift is instant.
    assert_eq!(cx.closed(), [BANNER]);
    assert!(shell.notifications.banner.is_none());
    assert_eq!(shell.notifications.list.len(), 1);
    assert_eq!(shell.unread(), 1);
}

#[test]
fn swipes_dismiss_clicks_open_and_do_not_disturb_skips_the_banner() {
    let mut shell = test_shell("swipe");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([show(1, "Onyx", "Build finished")], &mut cx);
    shell.update(
        Msg::BannerSwipe(0.0, -10.0),
        &mut UpdateCx::detached(BANNER),
    );
    assert!(shell.notifications.banner.is_some());
    let mut cx = UpdateCx::detached(BANNER);
    shell.update(Msg::BannerSwipe(0.0, -30.0), &mut cx);
    assert!(shell.notifications.banner.is_none());
    assert_eq!(shell.notifications.list.len(), 1);

    // A click opens the app and removes the notification.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([show(2, "Onyx", "Process exited")], &mut cx);
    shell.update(Msg::BannerOpen, &mut UpdateCx::detached(BANNER));
    assert!(shell.notifications.get(2).is_none());
    assert!(shell.notifications.banner.is_none());
    assert_eq!(shell.unread(), 1);

    shell.save_quick(|quick| quick.do_not_disturb = true);
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([show(3, "Onyx", "Quiet")], &mut cx);
    assert!(shell.notifications.banner.is_none());
    assert!(cx.opened().is_empty());
    assert_eq!(shell.unread(), 2);

    // Urgency decides whether a banner is shown and whether it stays open.
    shell.save_quick(|quick| quick.do_not_disturb = false);
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([rich_show(4, &[], crystal_ui::dbus::Urgency::Low)], &mut cx);
    assert!(shell.notifications.banner.is_none(), "low is quiet");
    shell.apply_notification_events(
        [rich_show(5, &[], crystal_ui::dbus::Urgency::Critical)],
        &mut cx,
    );
    let banner = shell.notifications.banner.unwrap();
    assert_eq!(banner.id, 5);
    assert!(banner.deadline.is_none(), "critical stays");
}

#[test]
fn muted_apps_are_dropped_before_the_shell_wakes() {
    let mut shell = test_shell("muted");
    let mut config = shell.config.current().clone();
    config.notifications.set_allowed("crystal.lattice", false);
    shell.config.save(config).unwrap();
    shell.apply_notification_filter();
    assert!(!shell.notification_filter.allows("Lattice"));
    assert!(!shell.notification_filter.allows("crystal-lattice"));
    assert!(shell.notification_filter.allows("Onyx"));
    // Anything already queued is dropped by the shell too.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([show(1, "Lattice", "Copy complete")], &mut cx);
    assert!(shell.notifications.list.is_empty());
    assert!(shell.notifications.banner.is_none());
}

#[test]
fn the_banner_shows_its_close_button_on_hover() {
    let mut shell = test_shell("banner-view");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([show(1, "Onyx", "Build finished")], &mut cx);
    let width = notify::BANNER_WIDTH + SHADOW_SIDE as u32 * 2;
    let Some(mut banner) = surface((width, 140), Tokens::default()) else {
        return;
    };
    banner.render_node(notify::banner_view(&shell));
    assert_eq!(labels(&banner), ["Onyx", "now", "Build finished", "body"]);
    let x = SHADOW_SIDE as f32 + 100.0;
    let y = SHADOW_TOP as f32 + 30.0;
    assert!(matches!(
        banner.pointer_move(x, y)[..],
        [Msg::BannerHover(true)]
    ));
    shell.update(Msg::BannerHover(true), &mut UpdateCx::detached(BANNER));
    banner.render_node(notify::banner_view(&shell));
    // The ✕ overhangs the card's top-left corner by 6px.
    let close = (
        SHADOW_SIDE as f32 - 6.0 + 11.0,
        SHADOW_TOP as f32 - 6.0 + 11.0,
    );
    assert!(matches!(
        click(&mut banner, close.0, close.1, PointerButton::Left)[..],
        [Msg::BannerDismiss]
    ));
    assert!(matches!(
        click(&mut banner, x, y, PointerButton::Left)[..],
        [Msg::BannerOpen]
    ));
    assert!(matches!(
        banner.pointer_leave()[..],
        [Msg::BannerHover(false)]
    ));
}

#[test]
fn the_centre_groups_stacks_expands_and_clears_the_badge() {
    let mut shell = test_shell("centre");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events(
        [
            show(1, "Onyx", "Build finished"),
            show(2, "Lattice", "Copy complete"),
            show(3, "Onyx", "Process exited"),
            show(4, "Onyx", "Tests passed"),
        ],
        &mut cx,
    );
    assert_eq!(shell.unread(), 4);
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::ClockButton, &mut cx);
    assert_eq!(shell.panel(), Some(Panel::Centre));
    assert_eq!(shell.unread(), 0);
    assert!(shell.notifications.banner.is_none());
    assert!(cx.opened().contains(&CENTRE));
    // Today, from the real clock (format_long_date has its own tests).
    assert_eq!(shell.notifications.date, crate::status::long_date());
    assert!(!shell.notifications.date.is_empty());
    // Relative times are fixed when the centre opens.
    shell.notifications.list[3].at = shell.notifications.opened_at - Duration::from_secs(300);

    let width = shell.popover_surface_width(Panel::Centre);
    let Some(mut centre) = surface((width, 700), Tokens::default()) else {
        return;
    };
    centre.render_node(notify::centre_view(&shell));
    let text = labels(&centre);
    let today = crate::status::long_date();
    for expected in [
        "09:41",
        today.as_str(),
        "Tests passed",
        "2 more from Onyx",
        "Copy complete",
    ] {
        assert!(text.iter().any(|label| label == expected), "{expected}");
    }
    // No tabs, Do Not Disturb, or worded buttons: Do Not Disturb lives in
    // Quick Settings and clearing is a round ✕ button.
    for gone in ["Today", "Notifications", "Do not disturb", "Clear all"] {
        assert!(!text.iter().any(|label| label == gone), "{gone}");
    }
    // Only the stack's top card is drawn in full, and clicking it expands the stack.
    assert!(!text.iter().any(|label| label == "Process exited"));
    let mut cards = Vec::new();
    centre.surface.tree.visit_preorder(|node| {
        if let crystal_ui::tree::NodeKind::Container(crystal_ui::layout::ContainerKind::Box(
            props,
        )) = &node.kind
            && props.radii.max_radius() == 18.0
        {
            cards.push(node.cached_rect);
        }
    });
    let card = cards[0];
    let (x, y) = (card.x + card.width / 2.0, card.y + card.height / 2.0);
    assert!(matches!(
        &click(&mut centre, x, y, PointerButton::Left)[..],
        [Msg::Expand(app)] if app == "crystal.onyx"
    ));

    shell.update(
        Msg::Expand("crystal.onyx".into()),
        &mut UpdateCx::detached(CENTRE),
    );
    centre.render_node(notify::centre_view(&shell));
    let text = labels(&centre);
    for expected in ["Process exited", "Build finished", "5 min ago"] {
        assert!(text.iter().any(|label| label == expected), "{expected}");
    }

    shell.update(
        Msg::ClearApp("crystal.onyx".into()),
        &mut UpdateCx::detached(CENTRE),
    );
    assert_eq!(shell.notifications.list.len(), 1);
    assert!(shell.notifications.expanded.is_empty());
    shell.update(Msg::ClearAll, &mut UpdateCx::detached(CENTRE));
    centre.render_node(notify::centre_view(&shell));
    let text = labels(&centre);
    assert!(text.iter().any(|label| label == "No notifications"));
    assert!(!text.iter().any(|label| label == "Clear all"));

    // While the centre is open, new notifications skip the banner and badge.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events([show(9, "Onyx", "Quiet")], &mut cx);
    assert!(shell.notifications.banner.is_none());
    assert_eq!(shell.unread(), 0);
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::ClockButton, &mut cx);
    assert_eq!(shell.panel(), None);
}

#[test]
fn config_errors_post_one_notification_and_withdraw_it() {
    let mut shell = test_shell("config-error");
    shell.config_error = Some("bad".into());
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.sync_config_error(&mut cx);
    shell.sync_config_error(&mut cx);
    assert_eq!(shell.notifications.list.len(), 1);
    assert_eq!(shell.notifications.banner.unwrap().id, notify::CONFIG_ERROR);
    shell.config_error = None;
    shell.sync_config_error(&mut cx);
    assert!(shell.notifications.list.is_empty());
    assert!(shell.notifications.banner.is_none());
}

fn state_body(
    workspace: u32,
    focus: (u64, u32),
    output: (u32, u32),
    layout: u32,
    occupancy: u16,
    phone: u32,
) -> Vec<u8> {
    [
        workspace,
        focus.0 as u32,
        (focus.0 >> 32) as u32,
        focus.1,
        output.0,
        output.1,
        layout,
        u32::from(occupancy),
        phone,
    ]
    .into_iter()
    .flat_map(u32::to_ne_bytes)
    .collect()
}

#[test]
fn phone_status_strip_dock_and_panel_fits() {
    let mut shell = test_shell("phone-layout");
    shell.windows.push(Window {
        client: 99,
        surface: 5,
        workspace: 4,
        minimized: false,
        title: "Files".into(),
        app_id: "crystal.lattice".into(),
        floating: false,
        maximized: false,
        fullscreen: false,
        pid: 0,
    });
    let mut cx = UpdateCx::detached(TASKBAR);
    shell
        .on_state(
            &state_body(
                0,
                (7, 3),
                (390, 844),
                protocol::LAYOUT_TILING,
                0b10_0001,
                protocol::PHONE_HOME,
            ),
            &mut cx,
        )
        .unwrap();
    assert!(cx.opened().contains(&STATUS_STRIP));
    assert!(shell.compact());
    assert_eq!(shell.taskbar_surface_height(), PHONE_TASKBAR_SURFACE_HEIGHT);
    assert_eq!(
        shell.dock_y,
        Some(844 - PHONE_TASKBAR_SURFACE_HEIGHT as i32)
    );

    // Status strip: time + unread count on left opens notifications; right opens Quick Settings.
    if let Some(mut strip) = surface((390, Theme::PHONE_STATUS_HEIGHT), Tokens::default()) {
        strip.render_node(taskbar::status_strip_view(&shell));
        assert!(labels(&strip).iter().any(|text| text == "09:41"));
        assert!(matches!(
            click(&mut strip, 35.0, 18.0, PointerButton::Left)[..],
            [Msg::ClockButton]
        ));
        assert!(matches!(
            click(&mut strip, 355.0, 18.0, PointerButton::Left)[..],
            [Msg::StatusButton]
        ));

        let mut unread_cx = UpdateCx::detached(TASKBAR);
        shell.apply_notification_events([show(1, "Onyx", "Alert")], &mut unread_cx);
        shell.save_quick(|quick| quick.do_not_disturb = true);
        strip.render_node(taskbar::status_strip_view(&shell));
        assert!(labels(&strip).iter().any(|text| text == "09:41  •1"));
        let mut has_moon = false;
        strip.surface.tree.visit_preorder(|node| {
            if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Icon(icon)) =
                &node.kind
                && icon.name == crystal_ui::icon::IconName::Moon
            {
                has_moon = true;
            }
        });
        assert!(has_moon);
    }

    // Phone dock: 56px tall, 22px radius, no workspace pills or layout diagram.
    if let Some(mut dock) = surface((390, PHONE_TASKBAR_SURFACE_HEIGHT), Tokens::default()) {
        dock.render_node(taskbar::view(&shell));
        assert!(labels(&dock).is_empty());
        let mut has_diagram = false;
        let mut has_dock_radius = false;
        dock.surface.tree.visit_preorder(|node| {
            if matches!(
                node.kind,
                crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Diagram(_))
            ) {
                has_diagram = true;
            }
            if let crystal_ui::tree::NodeKind::Container(crystal_ui::layout::ContainerKind::Box(
                props,
            )) = &node.kind
                && (props.radii.max_radius() - Theme::PHONE_TASKBAR_RADIUS as f32).abs() < 0.1
            {
                has_dock_radius = true;
            }
        });
        assert!(!has_diagram);
        assert!(has_dock_radius);
        // 3 apps + Start = 178px centered inside 390px -> x starts at 106.
        assert!(matches!(
            click(&mut dock, 126.0, 44.0, PointerButton::Left)[..],
            [Msg::StartButton]
        ));
        assert!(matches!(
            &click(&mut dock, 170.0, 44.0, PointerButton::Left)[..],
            [Msg::TaskbarApp(key)] if key == "crystal.onyx"
        ));
    }

    // Panel geometry: Start above 72px dock reserve, Quick Settings top-anchored under status strip.
    assert_eq!(
        shell.popover_surface_width(Panel::Quick),
        (390 - 16) + SHADOW_SIDE as u32 * 2
    );
    let quick_fit = shell.popover_fit(Panel::Quick, 0.0);
    assert!(!quick_fit.from_bottom);
    assert_eq!(quick_fit.x, 8 - SHADOW_SIDE);
    assert_eq!(quick_fit.y, notify::COMPACT_CENTRE_TOP - SHADOW_TOP);

    let start_fit = shell.popover_fit(Panel::Start, 0.0);
    assert!(start_fit.from_bottom);
    assert_eq!(start_fit.x, 8 - SHADOW_SIDE);
    assert_eq!(
        start_fit.y,
        844 - Theme::PHONE_TASKBAR_RESERVE as i32 + SHADOW_BOTTOM
    );

    let mut p_cx = UpdateCx::detached(QUICK);
    shell.power_menu(Panel::Quick, &mut p_cx);
    assert!(shell.menu.is_some());
    shell.close_menu(&mut p_cx);
    assert!(shell.buffer_has_long_press(WALLPAPER));
    shell.on_buffer_long_press(WALLPAPER, Point::new(200.0, 0.0), &mut p_cx);
    assert!(shell.menu.is_some());

    // Start on phone wraps its idle body in vertical scroll.
    if let Some(mut start) = surface(
        (shell.popover_surface_width(Panel::Start), 460),
        Tokens::default(),
    ) {
        shell.start.recent = vec![];
        start.render_node(start::view(&shell));
        let mut has_scroll = false;
        start.surface.tree.visit_preorder(|node| {
            if matches!(
                node.kind,
                crystal_ui::tree::NodeKind::Container(crystal_ui::layout::ContainerKind::Scroll(_))
            ) {
                has_scroll = true;
            }
        });
        assert!(has_scroll);
    }

    // Phone taskbar click and notification activation ignore workspaces (flat app list).
    let mut app_cx = UpdateCx::detached(TASKBAR);
    shell.taskbar_click("crystal.lattice", &mut app_cx);
    let reqs = app_cx.shell_requests();
    assert!(
        reqs.iter()
            .any(|(op, _)| *op == protocol::SHELL_REQ_ACTIVATE)
    );
    assert!(
        !reqs
            .iter()
            .any(|(op, _)| *op == protocol::SHELL_REQ_SET_WORKSPACE)
    );

    let mut ws_cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::Workspace(2), &mut ws_cx);
    shell.update(Msg::WorkspaceStep(1), &mut ws_cx);
    assert!(ws_cx.shell_requests().is_empty());
}

#[test]
fn phone_dock_slides_on_app_transition_and_switcher_closes_panels_and_banner() {
    let mut shell = test_shell("phone-dock");
    let mut animated = shell.config.current().clone();
    animated.animations = true;
    shell.config.save(animated).unwrap();

    let mut cx = UpdateCx::detached(TASKBAR);
    shell
        .on_state(
            &state_body(
                0,
                (0, 0),
                (390, 844),
                protocol::LAYOUT_TILING,
                0,
                protocol::PHONE_HOME,
            ),
            &mut cx,
        )
        .unwrap();
    assert!(shell.next_frame.is_none());
    assert_eq!(
        shell.dock_y,
        Some(844 - PHONE_TASKBAR_SURFACE_HEIGHT as i32)
    );

    // Entering an app slides the dock off-screen over `ANIMATION_DOCK_MS`.
    shell
        .on_state(
            &state_body(
                0,
                (7, 3),
                (390, 844),
                protocol::LAYOUT_TILING,
                0,
                protocol::PHONE_APP,
            ),
            &mut cx,
        )
        .unwrap();
    assert!(shell.next_frame.is_some());
    let mid = Instant::now() + Duration::from_millis(Theme::ANIMATION_DOCK_MS / 2);
    shell.on_deadline(mid, &mut cx);
    let y_mid = shell.dock_y.unwrap();
    assert!(y_mid > 844 - PHONE_TASKBAR_SURFACE_HEIGHT as i32 && y_mid <= 844);

    let done = Instant::now() + Duration::from_millis(Theme::ANIMATION_DOCK_MS + 40);
    shell.on_deadline(done, &mut cx);
    assert_eq!(shell.dock_y, Some(844));
    assert!(shell.next_frame.is_none());

    // Returning home slides the dock back into view.
    shell
        .on_state(
            &state_body(
                0,
                (0, 0),
                (390, 844),
                protocol::LAYOUT_TILING,
                0,
                protocol::PHONE_HOME,
            ),
            &mut cx,
        )
        .unwrap();
    assert!(shell.next_frame.is_some());
    let back = Instant::now() + Duration::from_millis(Theme::ANIMATION_DOCK_MS + 40);
    shell.on_deadline(back, &mut cx);
    assert_eq!(
        shell.dock_y,
        Some(844 - PHONE_TASKBAR_SURFACE_HEIGHT as i32)
    );
    assert!(shell.next_frame.is_none());

    // Opening the switcher closes any open panel and clears any live banner immediately.
    let mut panel_cx = UpdateCx::detached(TASKBAR);
    shell.set_panel(Some(Panel::Start), &mut panel_cx);
    shell.apply_notification_events([show(10, "Onyx", "Banner")], &mut panel_cx);
    assert_eq!(shell.panel(), Some(Panel::Start));
    assert!(shell.notifications.banner.is_some());
    shell.banner_mapped = true;

    let mut sw_cx = UpdateCx::detached(TASKBAR);
    shell.on_open_panel(protocol::PANEL_SWITCHER, &mut sw_cx);
    assert_eq!(shell.panel(), None);
    assert!(shell.notifications.banner.is_none());
    assert!(!shell.banner_mapped);
    assert!(sw_cx.closed().contains(&BANNER));

    // Let the closing panel finish fading out, however fast this ran.
    let faded = Instant::now() + Duration::from_secs(1);
    shell.on_deadline(faded, &mut sw_cx);
    assert!(shell.next_frame.is_none());

    // Resizing back to desktop closes the status strip and places the desktop taskbar with no dock slide.
    let mut desk_cx = UpdateCx::detached(TASKBAR);
    shell
        .on_state(
            &state_body(
                0,
                (7, 3),
                (1920, 1080),
                protocol::LAYOUT_TILING,
                0,
                protocol::PHONE_OFF,
            ),
            &mut desk_cx,
        )
        .unwrap();
    assert!(!shell.compact());
    assert!(desk_cx.closed().contains(&STATUS_STRIP));
    assert_eq!(shell.dock_y, Some(1080 - TASKBAR_SURFACE_HEIGHT as i32));
    assert!(shell.next_frame.is_none());
}

#[test]
fn clipboard_history_panel_renders_navigates_and_sends_paste_pin_delete_clear() {
    let mut shell = test_shell("clipboard");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_open_panel(protocol::PANEL_CLIPBOARD, &mut cx);
    assert_eq!(shell.panel(), Some(Panel::Clipboard));

    // Empty state renders cleanly.
    if let Some(mut s) = surface(
        (shell.popover_surface_width(Panel::Clipboard), 320),
        Tokens::default(),
    ) {
        let frame = s.render_node(crate::clipboard::view(&shell));
        assert!(!frame.damage.is_empty());
    }

    // Receive two clipboard items from the compositor.
    let item_body = |id: u64, pinned: bool, text: &str| {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(id as u32).to_ne_bytes());
        bytes.extend_from_slice(&((id >> 32) as u32).to_ne_bytes());
        bytes.extend_from_slice(&u32::from(pinned).to_ne_bytes());
        let len = (text.len() + 1) as u32;
        bytes.extend_from_slice(&len.to_ne_bytes());
        bytes.extend_from_slice(text.as_bytes());
        bytes.push(0);
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
        // A text entry: kind 0, no thumbnail (an empty array).
        for value in [0u32, 0, 0, 0] {
            bytes.extend_from_slice(&value.to_ne_bytes());
        }
        bytes
    };
    let mut proto_cx = UpdateCx::detached(TASKBAR);
    shell.on_protocol(protocol::SHELL_EVT_CLIPBOARD_CLEAR, &[], &mut proto_cx);
    shell.on_protocol(
        protocol::SHELL_EVT_CLIPBOARD_ITEM,
        &item_body(1, false, "First snippet"),
        &mut proto_cx,
    );
    shell.on_protocol(
        protocol::SHELL_EVT_CLIPBOARD_ITEM,
        &item_body(2, true, "Pinned snippet"),
        &mut proto_cx,
    );
    assert_eq!(shell.clipboard.items.len(), 2);
    assert_eq!(shell.clipboard.selected, 0);
    assert_eq!(shell.clipboard.items[0].kind, crate::clipboard::Kind::Text);
    assert!(crate::clipboard::thumbnail(2, 1, &[0; 8]).is_some());
    assert!(crate::clipboard::thumbnail(2, 1, &[0; 7]).is_none());

    if let Some(mut s) = surface(
        (shell.popover_surface_width(Panel::Clipboard), 400),
        Tokens::default(),
    ) {
        let frame = s.render_node(crate::clipboard::view(&shell));
        assert!(!frame.damage.is_empty());
    }

    // Down arrow moves selection to item 2, Enter pastes it and closes the panel.
    let mut key_cx = UpdateCx::detached(CLIPBOARD);
    shell.on_key(
        CLIPBOARD,
        &KeyEvent::new(108, true, crystal_ui::event::Modifiers::default()),
        &mut key_cx,
    );
    assert_eq!(shell.clipboard.selected, 1);
    shell.on_key(
        CLIPBOARD,
        &KeyEvent::new(28, true, crystal_ui::event::Modifiers::default()),
        &mut key_cx,
    );
    assert_eq!(shell.panel(), None);
}

fn media_key(shell: &mut Shell, key: u32, cx: &mut UpdateCx) {
    let mut body = Vec::new();
    body.extend_from_slice(&key.to_ne_bytes());
    shell.on_protocol(protocol::SHELL_EVT_MEDIA_KEY, &body, cx);
}

#[test]
fn media_keys_step_volume_and_brightness_and_show_the_osd() {
    let mut shell = test_shell("media-keys");
    let mut cx = UpdateCx::detached(TASKBAR);
    assert_eq!(shell.volume(), 60);

    media_key(&mut shell, crate::osd::KEY_VOLUME_UP, &mut cx);
    assert_eq!(shell.volume(), 65);
    let osd = shell.osd.unwrap();
    assert_eq!(
        (osd.kind, osd.level, osd.muted),
        (crate::osd::Kind::Volume, 65, false)
    );
    assert_eq!(cx.opened(), [OSD]);

    // Further presses update the showing OSD and push its deadline back.
    let first = osd.deadline.unwrap();
    std::thread::sleep(Duration::from_millis(2));
    let mut cx = UpdateCx::detached(TASKBAR);
    media_key(&mut shell, crate::osd::KEY_MUTE, &mut cx);
    assert!(cx.opened().is_empty());
    assert!(shell.status.muted());
    assert_eq!(shell.osd.unwrap().text(), "Muted");
    assert!(shell.osd.unwrap().deadline.unwrap() > first);
    media_key(&mut shell, crate::osd::KEY_VOLUME_DOWN, &mut cx);
    assert_eq!((shell.volume(), shell.status.muted()), (60, true));
    media_key(&mut shell, crate::osd::KEY_VOLUME_UP, &mut cx);
    assert_eq!((shell.volume(), shell.status.muted()), (65, false));

    media_key(&mut shell, crate::osd::KEY_BRIGHTNESS_DOWN, &mut cx);
    assert_eq!(shell.brightness(), 75);
    assert_eq!(shell.osd.unwrap().kind, crate::osd::Kind::Brightness);

    if let Some(mut s) = surface(
        (crate::osd::WIDTH + SHADOW_SIDE as u32 * 2, 120),
        Tokens::default(),
    ) {
        let frame = s.render_node(crate::osd::view(shell.osd.as_ref()));
        assert!(!frame.damage.is_empty());
    }

    // The deadline fades it out (instantly with motion off), closes the
    // surface, and only then saves the levels.
    assert_eq!(shell.quick().volume, 60);
    let deadline = shell.osd.unwrap().deadline.unwrap();
    assert_eq!(shell.next_deadline(), Some(deadline.min(shell.next_minute)));
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_deadline(deadline, &mut cx);
    assert_eq!(cx.closed(), [OSD]);
    assert!(shell.osd.is_none());
    assert_eq!((shell.quick().volume, shell.quick().brightness), (65, 75));

    // Without an audio server or backlight, media keys report that and unknown codes are ignored.
    shell.status.sink = None;
    shell.status.brightness = None;
    let mut cx = UpdateCx::detached(TASKBAR);
    media_key(&mut shell, crate::osd::KEY_VOLUME_UP, &mut cx);
    assert_eq!(shell.osd.unwrap().text(), "No sound output");
    media_key(&mut shell, crate::osd::KEY_BRIGHTNESS_UP, &mut cx);
    assert_eq!(shell.osd.unwrap().text(), "No adjustable backlight");
    media_key(&mut shell, 30, &mut cx);
    assert_eq!(shell.osd.unwrap().kind, crate::osd::Kind::NoBacklight);
}

#[test]
fn taskbar_click_minimizes_and_restores_in_tiling_and_start_right_click_opens_menu() {
    let mut shell = test_shell("taskbar-minimize-restore");
    shell.output = (1920, 1080);
    shell.layout = Layout::Tiling;
    shell.workspace = 0;
    shell.focus = (7, 1);
    shell.windows.clear();
    shell.windows.push(Window {
        client: 7,
        surface: 1,
        workspace: 0,
        minimized: false,
        title: "Onyx".into(),
        app_id: "crystal.onyx".into(),
        floating: false,
        maximized: false,
        fullscreen: false,
        pid: 0,
    });

    // Clicking an open focused app in tiling layout minimizes it.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.taskbar_click("crystal.onyx", &mut cx);
    assert_eq!(
        cx.shell_requests()
            .iter()
            .map(|(op, _)| *op)
            .collect::<Vec<_>>(),
        [protocol::SHELL_REQ_MINIMIZE]
    );

    // Once minimized, clicking its icon restores (activates) it.
    shell.windows[0].minimized = true;
    shell.focus = (0, 0);
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.taskbar_click("crystal.onyx", &mut cx);
    assert_eq!(
        cx.shell_requests()
            .iter()
            .map(|(op, _)| *op)
            .collect::<Vec<_>>(),
        [protocol::SHELL_REQ_ACTIVATE]
    );

    // Right-clicking an app in Start opens its app menu (pin/unpin + close).
    let mut cx = UpdateCx::detached(START);
    shell.update(Msg::StartAppMenu("crystal.onyx".into()), &mut cx);
    assert!(shell.menu.is_some());
    assert_eq!(cx.opened(), [MENU]);
}

/// Icons are often installed after their `.desktop` file, and an upgrade
/// replaces them under the same name.
#[test]
fn logos_follow_icon_files_under_an_unchanged_name() {
    let mut shell = test_shell("logo-files");
    shell.deterministic = false;
    let dir = std::env::temp_dir().join(format!("crystal-logo-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let icon = dir.join("icon.png");
    let app = |id: &str| crystal_ui::apps::AppEntry {
        id: id.into(),
        name: id.into(),
        kind: "Utility".into(),
        command: vec!["true".into()],
        icon: Some(icon.display().to_string()),
        terminal: false,
        working_dir: None,
    };
    let write = |side: u32| {
        let pixels = vec![0xff11_2233; (side * side) as usize];
        std::fs::write(
            &icon,
            crystal_renderer::encode_png(side, side, &pixels).unwrap(),
        )
        .unwrap();
    };
    const KEY: &str = "crystal-test-logo-app";
    // Loads the logo as a window of the app would; its width, if it has one.
    let width = |shell: &mut Shell| {
        shell.load_logo_for_key(KEY, None, None);
        shell.logos[KEY].as_ref().map(|logo| logo.width)
    };
    shell.apps = vec![app(KEY)];
    let _ = std::fs::remove_file(&icon);
    assert_eq!(width(&mut shell), None);

    let mut cx = UpdateCx::detached(TASKBAR);
    write(8);
    shell.apply_apps(vec![app(KEY)], &mut cx);
    assert_eq!(width(&mut shell), Some(8));

    // Another app's install keeps the decoded logo.
    let pixels = |shell: &Shell| shell.logos[KEY].as_ref().unwrap().pixels.clone();
    let before = pixels(&shell);
    shell.apply_apps(vec![app(KEY), app("crystal-test-other")], &mut cx);
    assert!(std::sync::Arc::ptr_eq(&before, &pixels(&shell)));

    write(16);
    shell.apply_apps(vec![app(KEY), app("crystal-test-other")], &mut cx);
    assert_eq!(width(&mut shell), Some(16));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn usage_panel_and_tray_auto_update_on_desktop() {
    let mut shell = test_shell("usage-live");
    shell.deterministic = false;
    shell.output = (1920, 1080);
    // On mains power.
    if let Some(battery) = &mut shell.status.battery {
        battery.charging = true;
    }

    // Opening the usage panel arms a 2-second refresh deadline.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::UsageButton, &mut cx);
    let first = shell
        .next_usage
        .expect("opening usage panel must arm live refresh");
    assert_eq!(shell.next_deadline(), Some(first.min(shell.next_minute)));

    // Firing the deadline while open reschedules the next sample.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_deadline(first, &mut cx);
    let second = shell
        .next_usage
        .expect("open usage panel must reschedule refresh");
    assert_eq!(second, first + USAGE_REFRESH);

    // Closing the panel immediately stops the 2-second refresh, on mains power
    // too: the closed tray waits for the minute.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::UsageButton, &mut cx);
    assert!(shell.next_usage.is_none());

    if let Some(battery) = &mut shell.status.battery {
        battery.charging = false;
    }
    // The open panel stays live on battery.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::UsageButton, &mut cx);
    let open_due = shell.next_usage.expect("open panel refreshes on battery");
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_deadline(open_due, &mut cx);
    assert_eq!(shell.next_usage, Some(open_due + USAGE_REFRESH));

    // Compact (phone) layouts have no usage applet and clear the timer.
    shell.output = (390, 844);
    let due = shell.next_usage.unwrap();
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_deadline(due, &mut cx);
    assert!(shell.next_usage.is_none());
}

#[test]
fn low_battery_at_30_warns_enables_power_saver_and_clears_when_charging() {
    let mut shell = test_shell("low-battery-30");
    let mut cx = UpdateCx::detached(TASKBAR);

    // Charging shows the green bolt icon state.
    let charging = crystal_sys::power::Battery {
        percent: 28,
        charging: true,
        minutes_left: None,
        health_percent: Some(95),
        cycle_count: None,
    };
    assert_eq!(
        crate::taskbar::battery_icon_for(charging, false),
        (
            crystal_ui::icon::IconName::Bolt,
            crystal_ui::theme::ColorToken::Ok,
        )
    );

    // Dropping to 30% while discharging shows the warning banner and turns on
    // power saver automatically (indicated by the amber leaf icon state).
    let low = crystal_sys::power::Battery {
        percent: 30,
        charging: false,
        minutes_left: Some(45),
        health_percent: Some(95),
        cycle_count: None,
    };
    shell.status.battery = Some(low);
    assert!(!shell.quick().power_saver);
    shell.check_auto_saver(&mut cx);
    assert!(shell.quick().power_saver);
    assert_eq!(
        crate::taskbar::battery_icon_for(low, true),
        (
            crystal_ui::icon::IconName::Leaf,
            crystal_ui::theme::ColorToken::Warn,
        )
    );
    let warning = shell
        .notifications
        .get(notify::LOW_BATTERY)
        .expect("low battery warning notification must be posted");
    assert_eq!(warning.summary, "Low battery (30%)");
    assert_eq!(
        shell.notifications.banner.map(|b| b.id),
        Some(notify::LOW_BATTERY)
    );

    // Plugging in clears the low-battery warning and keeps power saver on
    // until charge reaches 80%.
    shell.status.battery = Some(charging);
    shell.check_auto_saver(&mut cx);
    assert!(shell.notifications.get(notify::LOW_BATTERY).is_none());
    assert!(shell.low_battery_armed);
    assert!(shell.quick().power_saver);

    // Reaching 80% while charging turns power saver off automatically.
    shell.status.battery = Some(crystal_sys::power::Battery {
        percent: 80,
        charging: true,
        minutes_left: None,
        health_percent: Some(95),
        cycle_count: None,
    });
    shell.check_auto_saver(&mut cx);
    assert!(!shell.quick().power_saver);
}

#[test]
fn critical_battery_at_10_schedules_safe_shutdown_and_cancels_on_charge() {
    let mut shell = test_shell("critical-battery-10");
    let mut cx = UpdateCx::detached(TASKBAR);

    // Dropping to 10% while discharging posts a critical warning and schedules
    // a safe shutdown deadline.
    shell.status.battery = Some(crystal_sys::power::Battery {
        percent: 10,
        charging: false,
        minutes_left: Some(12),
        health_percent: Some(95),
        cycle_count: None,
    });
    shell.check_auto_saver(&mut cx);
    let due = shell
        .critical_shutdown_at
        .expect("10% battery must schedule safe shutdown");
    assert_eq!(
        shell
            .notifications
            .get(notify::LOW_BATTERY)
            .map(|n| n.summary.as_str()),
        Some("Critical battery (10%)")
    );
    assert!(shell.next_deadline().is_some_and(|d| d <= due));

    // Plugging in cancels the pending shutdown.
    shell.status.battery = Some(crystal_sys::power::Battery {
        percent: 10,
        charging: true,
        minutes_left: None,
        health_percent: Some(95),
        cycle_count: None,
    });
    shell.check_auto_saver(&mut cx);
    assert!(shell.critical_shutdown_at.is_none());
    assert!(!shell.critical_shutdown_triggered);

    // Unplugging again at 10% re-schedules and fires safe shutdown at the
    // deadline (in non-system test session this sends logout safely).
    shell.status.battery = Some(crystal_sys::power::Battery {
        percent: 10,
        charging: false,
        minutes_left: Some(12),
        health_percent: Some(95),
        cycle_count: None,
    });
    shell.check_auto_saver(&mut cx);
    let due = shell.critical_shutdown_at.unwrap();
    shell.on_deadline(due, &mut cx);
    assert!(shell.critical_shutdown_at.is_none());
    assert!(shell.critical_shutdown_triggered);
}

#[test]
fn block_sleep_tray_button_toggles_config_and_shows_osd() {
    let mut shell = test_shell("block-sleep");
    assert!(!shell.quick().block_sleep);

    let Some(mut bar) = surface((1920, TASKBAR_SURFACE_HEIGHT), Tokens::default()) else {
        return;
    };
    bar.render_node(taskbar::view(&shell));
    let mut eye_rect = None;
    bar.surface.tree.visit_preorder(|node| {
        if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::Icon(icon)) =
            &node.kind
            && icon.name == crystal_ui::icon::IconName::Eye
        {
            eye_rect = Some(node.cached_rect);
        }
    });
    let eye = eye_rect.expect("system tray must show the block-sleep eye icon");
    let msgs = click(
        &mut bar,
        eye.x + eye.width * 0.5,
        eye.y + eye.height * 0.5,
        PointerButton::Left,
    );
    assert!(matches!(msgs[..], [Msg::Toggle(Toggle::BlockSleep)]));

    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::Toggle(Toggle::BlockSleep), &mut cx);
    assert!(shell.quick().block_sleep);
    assert_eq!(
        shell.osd.map(|osd| osd.text()),
        Some("Sleep blocked".into())
    );

    shell.update(Msg::Toggle(Toggle::BlockSleep), &mut cx);
    assert!(!shell.quick().block_sleep);
    assert_eq!(
        shell.osd.map(|osd| osd.text()),
        Some("Sleep allowed".into())
    );

    let state = start::StartState {
        query: "sleep".into(),
        ..Default::default()
    };
    assert_eq!(
        state.items(&shell.apps, false),
        [start::Item::Action(start::Action::BlockSleep)]
    );
}

#[test]
fn system_tray_app_renders_and_dispatches_clicks() {
    let mut shell = test_shell("sni-tray");
    let mut tray = tray::Tray::disconnected();
    let logo = crystal_ui::appicon::from_argb_be(2, 2, &[0xff; 16]).unwrap();
    let key = ":1.99/org/ayatana/NotificationItem/t3code".to_string();
    tray.push_test_item(tray::TrayItem {
        key: key.clone(),
        bus_name: ":1.99".into(),
        owner: ":1.99".into(),
        path: "/org/ayatana/NotificationItem/t3code".into(),
        id: "t3code".into(),
        title: "T3 Code".into(),
        status: tray::ItemStatus::Active,
        icon_name: String::new(),
        icon_theme_path: String::new(),
        attention_icon_name: String::new(),
        item_is_menu: false,
        menu_path: Some("/com/canonical/menu".into()),
        logo: Some(logo),
    });
    tray.push_test_item(tray::TrayItem {
        key: ":1.100/StatusNotifierItem".into(),
        bus_name: ":1.100".into(),
        owner: ":1.100".into(),
        path: "/StatusNotifierItem".into(),
        id: "hidden".into(),
        title: "Hidden".into(),
        status: tray::ItemStatus::Passive,
        icon_name: String::new(),
        icon_theme_path: String::new(),
        attention_icon_name: String::new(),
        item_is_menu: false,
        menu_path: None,
        logo: None,
    });
    shell.tray = Some(tray);

    let Some(mut bar) = surface((1920, TASKBAR_SURFACE_HEIGHT), Tokens::default()) else {
        return;
    };
    bar.render_node(taskbar::view(&shell));
    let mut logo_rects = Vec::new();
    bar.surface.tree.visit_preorder(|node| {
        if let crystal_ui::tree::NodeKind::Leaf(crystal_ui::widgets::LeafWidget::AppLogo(_)) =
            &node.kind
        {
            logo_rects.push(node.cached_rect);
        }
    });
    // The active tray app renders on the right half of the taskbar; the passive one is hidden.
    let tray_rect = logo_rects
        .into_iter()
        .find(|rect| rect.x > 960.0)
        .expect("active tray item must appear on the right side of the taskbar");

    let left = click(
        &mut bar,
        tray_rect.x + tray_rect.width * 0.5,
        tray_rect.y + tray_rect.height * 0.5,
        PointerButton::Left,
    );
    assert!(matches!(&left[..], [Msg::TrayActivate(k)] if k == &key));

    let right = click(
        &mut bar,
        tray_rect.x + tray_rect.width * 0.5,
        tray_rect.y + tray_rect.height * 0.5,
        PointerButton::Right,
    );
    assert!(matches!(&right[..], [Msg::TrayMenu(k)] if k == &key));
}

#[test]
fn uevent_cooldown_rearms_within_seconds_instead_of_waiting_a_minute() {
    let mut shell = test_shell("uevent-cooldown");
    let mut cx = UpdateCx::detached(TASKBAR);
    let now = Instant::now();
    shell.next_minute = now + Duration::from_secs(60);
    let rearm = now + UEVENT_COOLDOWN;
    shell.uevents_rearm_at = Some(rearm);

    assert_eq!(shell.next_deadline(), Some(rearm));
    shell.on_deadline(rearm, &mut cx);
    assert!(shell.uevents_rearm_at.is_none());
}

/// A battery that reports twice a second costs no wakeup beyond the
/// minute's: a report that changes nothing disarms uevents until the
/// minute, and reports queued since keep them disarmed.
#[test]
fn a_chatty_battery_stays_disarmed_until_the_minute() {
    let mut shell = test_shell("uevent-chatty");
    let now = Instant::now();
    shell.next_minute = now + Duration::from_secs(60);
    // A report that changes nothing shown: chatty at once, no cooldown timer.
    assert_eq!(
        shell.uevent_rearm_at(true, false, false, now),
        Some(shell.next_minute)
    );
    // At the minute, reports queued while disarmed keep it so.
    shell.next_minute = now + Duration::from_secs(120);
    let minute = now + Duration::from_secs(60);
    assert_eq!(
        shell.uevent_rearm_at(true, false, false, minute),
        Some(shell.next_minute)
    );
    // Nothing queued re-arms.
    assert_eq!(shell.uevent_rearm_at(false, false, false, minute), None);

    // A real change (the charger) on a quiet driver waits out the
    // cooldown; a report queued in it means chatty after all.
    let mut shell = test_shell("uevent-plug");
    shell.next_minute = now + Duration::from_secs(60);
    assert_eq!(
        shell.uevent_rearm_at(true, false, true, now),
        Some(now + UEVENT_COOLDOWN)
    );
    let cooldown = now + UEVENT_COOLDOWN;
    assert_eq!(
        shell.uevent_rearm_at(true, false, false, cooldown),
        Some(shell.next_minute)
    );
    // Brightness keys are not a chatty battery.
    let mut shell = test_shell("uevent-backlight");
    assert_eq!(
        shell.uevent_rearm_at(false, true, false, now),
        Some(now + UEVENT_COOLDOWN)
    );
    assert_eq!(
        shell.uevent_rearm_at(false, true, true, cooldown),
        Some(cooldown + UEVENT_COOLDOWN)
    );
}

/// I8: the taskbar shows which consumer reads windows, with a label a
/// screen reader can speak, and nothing while none does.
#[test]
fn reading_indicator_follows_the_compositor() {
    let mut shell = test_shell("reading");
    let labels = |shell: &Shell| -> Vec<String> {
        let mut tree = crystal_ui::tree::Tree::new();
        tree.reconcile(taskbar::view(shell));
        crystal_ui::a11y::snapshot(&tree)
            .nodes
            .into_iter()
            .map(|node| node.label)
            .filter(|label| label.contains("reading windows"))
            .collect()
    };
    assert!(taskbar::reading_indicator(&shell).is_none());
    assert!(labels(&shell).is_empty());
    shell.a11y_reading = taskbar::READING_SCREEN_READER;
    assert_eq!(labels(&shell), ["Screen reader is reading windows"]);
    let agent = "AI connection is reading windows. End the session";
    shell.a11y_reading = taskbar::READING_AGENT;
    assert_eq!(labels(&shell), [agent]);
    shell.a11y_reading = taskbar::READING_SCREEN_READER | taskbar::READING_AGENT;
    assert_eq!(labels(&shell), ["Screen reader is reading windows", agent]);
}

fn rich_show(
    id: u32,
    actions: &[(&str, &str)],
    urgency: crystal_ui::dbus::Urgency,
) -> crystal_ui::dbus::NotificationEvent {
    crystal_ui::dbus::NotificationEvent::Show(Box::new(crystal_ui::dbus::IncomingNotification {
        id,
        app: "Chat".into(),
        summary: "Ada".into(),
        body: "Lunch?".into(),
        actions: actions
            .iter()
            .map(|(key, label)| ((*key).to_owned(), (*label).to_owned()))
            .collect(),
        urgency,
        ..Default::default()
    }))
}

#[test]
fn notification_actions_replies_and_dismissals_reach_the_sender() {
    use crystal_ui::dbus::{NotificationReply, Urgency};
    let mut shell = test_shell("desktop");
    let outbox = Arc::new(crystal_ui::dbus::NotificationOutbox::new().unwrap());
    shell.notification_outbox = Some(Arc::clone(&outbox));
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.apply_notification_events(
        [rich_show(
            7,
            &[
                ("default", "Open"),
                ("mute", "Mute"),
                ("inline-reply", "Reply"),
            ],
            Urgency::Normal,
        )],
        &mut cx,
    );
    let rich = &shell.notifications.get(7).unwrap().rich;
    assert_eq!(rich.actions, vec![("mute".to_owned(), "Mute".to_owned())]);
    assert_eq!(rich.default_action.as_deref(), Some("default"));
    assert!(rich.reply.is_some());

    // Reply: the centre opens with the keyboard, typing fills the field.
    shell.update(Msg::ReplyStart(7), &mut cx);
    assert_eq!(shell.panel(), Some(Panel::Centre));
    for ch in "ok!".chars() {
        let key = KeyEvent {
            key: Key::Raw(0),
            code: 0,
            pressed: true,
            modifiers: Default::default(),
            text: Some(ch),
            mapped: Some(ch),
            shortcut: None,
        };
        shell.on_key(CENTRE, &key, &mut cx);
    }
    assert_eq!(shell.notifications.replying_to(7), Some("ok!"));
    shell.on_key(
        CENTRE,
        &KeyEvent::new(28, true, Default::default()),
        &mut cx,
    );
    assert_eq!(
        outbox.take(),
        vec![
            NotificationReply::Replied {
                id: 7,
                text: "ok!".into()
            },
            NotificationReply::Closed { id: 7, reason: 2 },
        ]
    );
    assert!(shell.notifications.get(7).is_none());

    // A button invokes its action; the card's click invokes `default`.
    shell.apply_notification_events(
        [
            rich_show(8, &[("mute", "Mute")], Urgency::Normal),
            rich_show(9, &[("default", "")], Urgency::Normal),
        ],
        &mut cx,
    );
    shell.update(Msg::NotificationAction(8, 0), &mut cx);
    shell.update(Msg::CardOpen(9), &mut cx);
    shell.update(Msg::ClearAll, &mut cx);
    assert_eq!(
        outbox.take(),
        vec![
            NotificationReply::Action {
                id: 8,
                key: "mute".into()
            },
            NotificationReply::Closed { id: 8, reason: 2 },
            NotificationReply::Action {
                id: 9,
                key: "default".into()
            },
            NotificationReply::Closed { id: 9, reason: 2 },
        ]
    );
}

#[test]
fn history_round_trips_without_shell_notifications() {
    let mut list = std::collections::VecDeque::new();
    let now = Instant::now();
    for (id, origin) in [
        (1, notify::Origin::Bus),
        (2, notify::Origin::Shell),
        (
            3,
            notify::Origin::Portal {
                app_id: "a".into(),
                id: "b".into(),
            },
        ),
    ] {
        list.push_back(Notification {
            id,
            app: "chat".into(),
            app_name: "Chat".into(),
            summary: format!("s{id}"),
            body: "b".into(),
            at: now - Duration::from_secs(120),
            rich: notify::Rich {
                origin,
                ..Default::default()
            },
        });
    }
    let restored = notify::parse_history(&notify::history_json(&list));
    let summaries: Vec<_> = restored.iter().map(|n| n.summary.as_str()).collect();
    assert_eq!(summaries, ["s1", "s3"]);
    assert_eq!(restored[0].id, notify::RESTORED_FIRST);
    assert_eq!(restored[0].rich.origin, notify::Origin::Restored);
    let age = now.saturating_duration_since(restored[0].at).as_secs();
    assert!((119..=122).contains(&age), "{age}");
    assert!(notify::parse_history("not json").is_empty());
}

#[test]
fn taskbar_hover_magnification_raises_hovered_item_and_neighbors_then_idles() {
    // Falloff is peaked at 0, subtle at 1, and zero beyond the radius.
    assert!((taskbar::hover_falloff(0.0) - 1.0).abs() < 1e-6);
    let n1 = taskbar::hover_falloff(1.0);
    assert!(
        n1 > 0.25 && n1 < 0.50,
        "neighbor falloff should be subtle: {n1}"
    );
    assert_eq!(taskbar::hover_falloff(3.0), 0.0);

    let mut shell = test_shell("taskbar-hover-magnify");
    let mut cfg = shell.config.current().clone();
    cfg.animations = true;
    shell.config.save(cfg).unwrap();
    let mut cx = UpdateCx::detached(TASKBAR);

    // Test shell pins: start (slot 0), onyx (slot 1), lattice (slot 2), refract (slot 3).
    shell.update(Msg::TaskbarHover("crystal.lattice".into()), &mut cx);
    assert!(shell.taskbar_magnify_animating);
    assert!(shell.next_frame.is_some());

    // Advance past the 140 ms transition: hovered item reaches 1.20x + lift,
    // immediate neighbors get a gentler boost, and animation stops waking.
    let settled = Instant::now() + TASKBAR_HOVER_DURATION + Duration::from_millis(20);
    shell.on_deadline(settled, &mut cx);
    assert!(!shell.taskbar_magnify_animating);
    assert_eq!(
        shell.next_frame, None,
        "resting on an icon must make zero wakeups"
    );

    let (lattice_scale, lattice_lift) = taskbar::item_magnify(&shell, "crystal.lattice", settled);
    let (onyx_scale, onyx_lift) = taskbar::item_magnify(&shell, "crystal.onyx", settled);
    let (refract_scale, refract_lift) = taskbar::item_magnify(&shell, "crystal.refract", settled);
    let (start_scale, start_lift) =
        taskbar::item_magnify(&shell, taskbar::START_HOVER_KEY, settled);

    assert!((lattice_scale - (1.0 + taskbar::HOVER_SCALE_BOOST)).abs() < 0.01);
    assert!((lattice_lift - taskbar::HOVER_LIFT_PX).abs() < 0.1);
    assert!(onyx_scale > 1.04 && onyx_scale < lattice_scale);
    assert!(onyx_lift > 0.5 && onyx_lift < lattice_lift);
    assert!((onyx_scale - refract_scale).abs() < 0.01);
    assert!((onyx_lift - refract_lift).abs() < 0.05);
    // Start is exempt from the app neighbour wave: untouched when an app is hovered.
    assert!((start_scale - 1.0).abs() < 1e-6);
    assert_eq!(start_lift, 0.0);

    // Hovering Start subtly scales it in place (no lift) without affecting apps.
    shell.taskbar_hover = Some(taskbar::START_HOVER_KEY.into());
    shell.update_taskbar_magnify(settled);
    let start_settled = settled + TASKBAR_HOVER_DURATION + Duration::from_millis(20);
    shell.on_deadline(start_settled, &mut cx);
    let (start_hover_scale, start_hover_lift) =
        taskbar::item_magnify(&shell, taskbar::START_HOVER_KEY, start_settled);
    let (onyx_after_start, _) = taskbar::item_magnify(&shell, "crystal.onyx", start_settled);
    assert!((start_hover_scale - (1.0 + taskbar::START_HOVER_SCALE_BOOST)).abs() < 0.01);
    assert_eq!(start_hover_lift, 0.0);
    assert!((onyx_after_start - 1.0).abs() < 0.01);

    // Leaving eases everything back to 1.0x and clears the map cleanly.
    shell.taskbar_hover = None;
    shell.update_taskbar_magnify(start_settled);
    assert!(shell.taskbar_magnify_animating);
    let cleared = start_settled + TASKBAR_HOVER_DURATION + Duration::from_millis(20);
    shell.on_deadline(cleared, &mut cx);
    assert!(!shell.taskbar_magnify_animating);
    assert_eq!(shell.next_frame, None);
    assert!(shell.taskbar_magnify.is_empty());

    // With animations disabled, hover magnification snaps without frame wakeups.
    let mut cfg = shell.config.current().clone();
    cfg.animations = false;
    shell.config.save(cfg).unwrap();
    shell.update(Msg::TaskbarHover("crystal.lattice".into()), &mut cx);
    assert!(!shell.taskbar_magnify_animating);
    assert_eq!(shell.next_frame, None);
    let (instant_scale, _) = taskbar::item_magnify(&shell, "crystal.lattice", Instant::now());
    assert!((instant_scale - (1.0 + taskbar::HOVER_SCALE_BOOST)).abs() < 0.01);
    shell.update(Msg::TaskbarUnhover("crystal.lattice".into()), &mut cx);
    assert!(shell.taskbar_magnify.is_empty());
}

#[test]
fn popover_opening_shimmer_runs_while_rising_then_clears_to_idle() {
    let mut shell = test_shell("popover-shimmer");
    let mut cfg = shell.config.current().clone();
    cfg.animations = true;
    shell.config.save(cfg).unwrap();
    let mut cx = UpdateCx::detached(TASKBAR);

    // Opening Start starts the rise + glass refraction shimmer.
    shell.update(Msg::StartButton, &mut cx);
    assert!(shell.popover_shimmer(Panel::Start).is_some());
    assert!(shell.next_frame.is_some());

    // Once the rise finishes, shimmer clears to None and wakeups stop.
    let done = Instant::now() + POPOVER_DURATION + Duration::from_millis(20);
    shell.on_deadline(done, &mut cx);
    assert_eq!(shell.popover_shimmer(Panel::Start), None);
    assert_eq!(shell.next_frame, None);

    // Closing Start does not re-trigger the opening shimmer.
    shell.update(Msg::StartButton, &mut cx);
    assert_eq!(shell.popover_shimmer(Panel::Start), None);

    // With animations disabled, opening Start never shimmers.
    let mut cfg = shell.config.current().clone();
    cfg.animations = false;
    shell.config.save(cfg).unwrap();
    shell.update(Msg::StartButton, &mut cx);
    assert_eq!(shell.popover_shimmer(Panel::Start), None);
}

/// The `set_active_panel` arguments the shell last sent.
fn active_panel_args(cx: &UpdateCx) -> Option<Vec<crystal_ui::WireArg>> {
    cx.shell_requests()
        .iter()
        .rev()
        .find(|(op, _)| *op == protocol::SHELL_REQ_SET_ACTIVE_PANEL)
        .map(|(_, args)| args.clone())
}

#[test]
fn quick_settings_and_the_centre_take_the_keyboard_and_esc_closes_them() {
    use crystal_ui::WireArg;
    let mut shell = test_shell("panel-keyboard");
    let esc = KeyEvent::new(1, true, crystal_ui::event::Modifiers::default());
    for (panel, which, surface) in [
        (protocol::PANEL_QUICK_SETTINGS, Panel::Quick, QUICK),
        (protocol::PANEL_NOTIFICATION_CENTRE, Panel::Centre, CENTRE),
    ] {
        let mut cx = UpdateCx::detached(TASKBAR);
        shell.on_open_panel(panel, &mut cx);
        assert_eq!(shell.panel(), Some(which));
        assert_eq!(
            active_panel_args(&cx),
            Some(vec![WireArg::Uint(panel), WireArg::Surface(surface)])
        );
        // Tab is left to the framework's focus.
        let tab = KeyEvent::new(15, true, crystal_ui::event::Modifiers::default());
        assert!(shell.on_key(surface, &tab, &mut cx).is_none());
        let mut cx = UpdateCx::detached(surface);
        assert!(shell.on_key(surface, &esc, &mut cx).is_some());
        assert_eq!(shell.panel(), None);
    }
}

#[test]
fn the_taskbar_takes_the_keyboard_until_esc_or_an_activation() {
    use crystal_ui::WireArg;
    let mut shell = test_shell("taskbar-keyboard");
    let key = |code| KeyEvent::new(code, true, crystal_ui::event::Modifiers::default());
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_open_panel(protocol::PANEL_TASKBAR, &mut cx);
    assert_eq!(
        active_panel_args(&cx),
        Some(vec![
            WireArg::Uint(protocol::PANEL_TASKBAR),
            WireArg::Surface(TASKBAR)
        ])
    );
    // Tab moves the framework's focus; the shell keeps the keyboard.
    let mut cx = UpdateCx::detached(TASKBAR);
    assert!(shell.on_key(TASKBAR, &key(15), &mut cx).is_none());
    assert_eq!(active_panel_args(&cx), None);
    // Enter gives the keyboard back and still lets the click through.
    assert!(shell.on_key(TASKBAR, &key(28), &mut cx).is_none());
    assert_eq!(
        active_panel_args(&cx),
        Some(vec![WireArg::Uint(protocol::PANEL_CLOSE), WireArg::Uint(0)])
    );
    // Esc gives it back too, and opening a panel replaces it.
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_open_panel(protocol::PANEL_TASKBAR, &mut cx);
    assert!(shell.on_key(TASKBAR, &key(1), &mut cx).is_some());
    assert_eq!(
        active_panel_args(&cx),
        Some(vec![WireArg::Uint(protocol::PANEL_CLOSE), WireArg::Uint(0)])
    );
    shell.on_open_panel(protocol::PANEL_TASKBAR, &mut cx);
    shell.on_open_panel(protocol::PANEL_QUICK_SETTINGS, &mut cx);
    assert!(!shell.taskbar_keyboard);
}

#[test]
fn tab_moves_start_off_the_search_and_enter_presses_the_focused_button() {
    let mut shell = test_shell("start-tab");
    let key = |code| KeyEvent::new(code, true, crystal_ui::event::Modifiers::default());
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_open_panel(protocol::PANEL_START, &mut cx);
    let mut cx = UpdateCx::detached(START);
    assert!(shell.on_key(START, &key(15), &mut cx).is_none());
    assert!(shell.on_key(START, &key(28), &mut cx).is_none());
    assert_eq!(shell.panel(), Some(Panel::Start));
    // An arrow returns to the search, whose Enter the shell handles.
    assert!(shell.on_key(START, &key(108), &mut cx).is_some());
    assert!(!shell.start_tabbed);
}

#[test]
fn wcag_shell_panels_names_targets_and_200_percent_fit() {
    use crystal_renderer::{SoftwareFont, Tokens};
    use crystal_ui::HeadlessSurface;
    use crystal_ui::a11y::{Role, WINDOW_NODE_ID, snapshot};
    use crystal_ui::geom::Scale;
    use crystal_ui::text::with_text_scale;

    fn check_surface(surface: &HeadlessSurface<Msg>, max_width: f32, context: &str) {
        let snap = snapshot(&surface.surface.tree);
        let mut interactive_nodes = Vec::new();
        for (idx, item) in snap.nodes.iter().enumerate() {
            if item.id == WINDOW_NODE_ID {
                continue;
            }
            if item.rect.width > 0 {
                let right = (item.rect.x + item.rect.width as i32) as f32;
                assert!(
                    item.rect.x >= -1 && right <= max_width + 1.0,
                    "WCAG 1.4.10 fail in {context}: {:?} ({:?}) x={}..{right:.1} > {max_width:.1}",
                    item.role,
                    item.label,
                    item.rect.x
                );
            }
            let interactive = matches!(
                item.role,
                Role::Button | Role::Toggle | Role::Slider | Role::TextField | Role::MenuItem
            );
            if !interactive {
                continue;
            }
            assert!(
                !item.label.trim().is_empty(),
                "WCAG 1.1.1 / 4.1.2 fail in {context}: {:?} has empty label",
                item.role
            );
            assert!(
                item.rect.width >= 24 && item.rect.height >= 24,
                "WCAG 2.5.8 fail in {context}: {:?} ({:?}) target {}x{} < 24x24",
                item.role,
                item.label,
                item.rect.width,
                item.rect.height
            );
            interactive_nodes.push((idx as u32, item));
        }
        // Check ancestor relationship so nested controls (e.g., buttons inside a
        // clickable notification card or clipboard card) are not flagged as overlaps.
        let is_ancestor = |parent_idx: u32, target_idx: u32| -> bool {
            let mut stack = snap.nodes[parent_idx as usize].children.clone();
            while let Some(c) = stack.pop() {
                if c == target_idx {
                    return true;
                }
                stack.extend_from_slice(&snap.nodes[c as usize].children);
            }
            false
        };
        let visible_rect = |node_id: u64, raw: crystal_wayland::a11y::Rect| {
            let mut x1 = raw.x as f32;
            let mut y1 = raw.y as f32;
            let mut x2 = (raw.x + raw.width as i32) as f32;
            let mut y2 = (raw.y + raw.height as i32) as f32;
            if let Some(mut idx) = surface
                .surface
                .tree
                .index_of(crystal_ui::tree::WidgetId::from(node_id))
            {
                while let Some(parent) = surface.surface.tree.node(idx).and_then(|n| n.parent) {
                    if let Some(pnode) = surface.surface.tree.node(parent)
                        && matches!(
                            pnode.kind,
                            crystal_ui::tree::NodeKind::Container(
                                crystal_ui::layout::ContainerKind::Scroll(_)
                            )
                        )
                    {
                        let r = pnode.cached_rect;
                        x1 = x1.max(r.x);
                        y1 = y1.max(r.y);
                        x2 = x2.min(r.x + r.width);
                        y2 = y2.min(r.y + r.height);
                    }
                    idx = parent;
                }
            }
            if x2 > x1 + 1.0 && y2 > y1 + 1.0 {
                Some((x1, y1, x2, y2))
            } else {
                None
            }
        };
        for (i, &(idx_a, a)) in interactive_nodes.iter().enumerate() {
            let Some((ax1, ay1, ax2, ay2)) = visible_rect(a.id, a.rect) else {
                continue;
            };
            for &(idx_b, b) in &interactive_nodes[i + 1..] {
                if is_ancestor(idx_a, idx_b) || is_ancestor(idx_b, idx_a) {
                    continue;
                }
                let Some((bx1, by1, bx2, by2)) = visible_rect(b.id, b.rect) else {
                    continue;
                };
                let ox = ax2.min(bx2) - ax1.max(bx1);
                let oy = ay2.min(by2) - ay1.max(by1);
                assert!(
                    ox <= 1.0 || oy <= 1.0,
                    "Interactive overlap in {context}: {:?} ({:?}, {:?}) vs {:?} ({:?}, {:?})",
                    a.role,
                    a.label,
                    a.rect,
                    b.role,
                    b.label,
                    b.rect
                );
            }
        }
    }

    let make_shell = |output: (u32, u32), phone: PhoneMode| {
        let mut shell = test_shell("wcag-shell");
        shell.output = output;
        shell.phone = phone;
        shell.status.date = "Mon 28 Dec".into();
        shell.status.clock = "12:34 PM".into();
        shell.notifications.date = "Mon 28 Dec".into();
        shell.usage.sample(&shell.apps, true);
        let mut cx = UpdateCx::detached(TASKBAR);
        shell.apply_notification_events(
            [
                show(1, "Onyx", "Build finished"),
                show(2, "Lattice", "Copy complete"),
                show(3, "Onyx", "Tests passed"),
            ],
            &mut cx,
        );
        shell.clipboard.items.push(clipboard::ClipboardItem {
            id: 1,
            text: "Copied accessibility note".into(),
            pinned: false,
            kind: clipboard::Kind::Text,
            thumb: None,
        });
        shell
    };

    type PanelView = fn(&Shell) -> crystal_ui::tree::Node<Msg>;

    for (mode_name, output, phone) in [
        ("desktop", (1280, 720), PhoneMode::Off),
        ("compact", (390, 844), PhoneMode::Home),
    ] {
        for scale in [1.0_f32, 2.0_f32] {
            let mut shell = make_shell(output, phone);

            let base_panels: [(&str, Panel, PanelView); 5] = [
                ("start-idle", Panel::Start, start::view),
                ("quick", Panel::Quick, quick::view),
                ("centre-grouped", Panel::Centre, notify::centre_view),
                ("usage", Panel::Usage, usage::view),
                ("clipboard", Panel::Clipboard, clipboard::view),
            ];
            for (name, panel, build) in base_panels {
                let width = with_text_scale(scale, || shell.popover_surface_width(panel));
                let font = SoftwareFont::open_default_ui().expect("default UI font");
                let mut surface = HeadlessSurface::new(width, output.1, Scale::ONE, font);
                surface.set_tokens(Tokens::derive(0.84, None, None, false));
                surface.set_text_scale(scale);
                let node = with_text_scale(scale, || build(&shell));
                surface.render_node(node);
                check_surface(
                    &surface,
                    width as f32,
                    &format!("{mode_name} {name} at {scale}x"),
                );
            }

            // Start: All apps view and Search results view.
            shell.start.all_apps = true;
            let start_w = with_text_scale(scale, || shell.popover_surface_width(Panel::Start));
            let mut start_all = HeadlessSurface::new(
                start_w,
                output.1,
                Scale::ONE,
                SoftwareFont::open_default_ui().expect("default UI font"),
            );
            start_all.set_tokens(Tokens::derive(0.84, None, None, false));
            start_all.set_text_scale(scale);
            let node = with_text_scale(scale, || start::view(&shell));
            start_all.render_node(node);
            check_surface(
                &start_all,
                start_w as f32,
                &format!("{mode_name} start-all-apps at {scale}x"),
            );

            shell.start.all_apps = false;
            shell.start.query = "o".into();
            let mut start_search = HeadlessSurface::new(
                start_w,
                output.1,
                Scale::ONE,
                SoftwareFont::open_default_ui().expect("default UI font"),
            );
            start_search.set_tokens(Tokens::derive(0.84, None, None, false));
            start_search.set_text_scale(scale);
            let node = with_text_scale(scale, || start::view(&shell));
            start_search.render_node(node);
            check_surface(
                &start_search,
                start_w as f32,
                &format!("{mode_name} start-search at {scale}x"),
            );

            // Notification Centre: expanded group + Today calendar tab.
            let centre_w = with_text_scale(scale, || shell.popover_surface_width(Panel::Centre));
            shell.notifications.expanded = vec!["Onyx".into()];
            let mut centre_exp = HeadlessSurface::new(
                centre_w,
                output.1,
                Scale::ONE,
                SoftwareFont::open_default_ui().expect("default UI font"),
            );
            centre_exp.set_tokens(Tokens::derive(0.84, None, None, false));
            centre_exp.set_text_scale(scale);
            let node = with_text_scale(scale, || notify::centre_view(&shell));
            centre_exp.render_node(node);
            check_surface(
                &centre_exp,
                centre_w as f32,
                &format!("{mode_name} centre-expanded at {scale}x"),
            );

            shell.notifications.tab = notify::CentreTab::Today;
            let mut centre_today = HeadlessSurface::new(
                centre_w,
                output.1,
                Scale::ONE,
                SoftwareFont::open_default_ui().expect("default UI font"),
            );
            centre_today.set_tokens(Tokens::derive(0.84, None, None, false));
            centre_today.set_text_scale(scale);
            let node = with_text_scale(scale, || notify::centre_view(&shell));
            centre_today.render_node(node);
            check_surface(
                &centre_today,
                centre_w as f32,
                &format!("{mode_name} centre-today at {scale}x"),
            );

            // Taskbar (caps text scale at 1.3x).
            let tb_scale = scale.min(1.3);
            let tb_h = if phone == PhoneMode::Off {
                Theme::TASKBAR_HEIGHT
            } else {
                Theme::PHONE_TASKBAR_RESERVE
            };
            let mut tb = HeadlessSurface::new(
                output.0,
                tb_h,
                Scale::ONE,
                SoftwareFont::open_default_ui().expect("default UI font"),
            );
            tb.set_tokens(Tokens::derive(0.84, None, None, false));
            tb.set_text_scale(tb_scale);
            let tb_node = with_text_scale(tb_scale, || taskbar::view(&shell));
            tb.render_node(tb_node);
            check_surface(
                &tb,
                output.0 as f32,
                &format!("{mode_name} taskbar at {tb_scale}x"),
            );
        }
    }
}

#[test]
fn other_displays_show_only_the_apps_open_there() {
    let mut shell = test_shell("screen-taskbar");
    let keys = |items: Vec<taskbar::Item>| -> Vec<String> {
        items.into_iter().map(|item| item.key).collect()
    };
    // Onyx is open on workspace 0; nothing is open on workspace 1, so its
    // display's taskbar shows no pins, only Start.
    assert!(taskbar::screen_items(&shell, 1).is_empty());
    assert_eq!(keys(taskbar::screen_items(&shell, 0)), ["crystal.onyx"]);
    shell.windows.push(Window {
        client: 9,
        surface: 2,
        workspace: 1,
        minimized: true,
        title: "Files".into(),
        app_id: "crystal.lattice".into(),
        floating: false,
        maximized: false,
        fullscreen: false,
        pid: 0,
    });
    // A minimized window still counts as open.
    assert_eq!(keys(taskbar::screen_items(&shell, 1)), ["crystal.lattice"]);
}

/// Wayland `string` argument bytes: length with the NUL, then padding.
fn wire_string(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend_from_slice(&(text.len() as u32 + 1).to_ne_bytes());
    bytes.extend_from_slice(text.as_bytes());
    bytes.push(0);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
}

fn agent_consent_event(shell: &mut Shell, session: u32, requester: &str, control: bool) {
    let mut body = session.to_ne_bytes().to_vec();
    wire_string(&mut body, requester);
    body.extend_from_slice(&u32::from(control).to_ne_bytes());
    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_protocol(protocol::SHELL_EVT_AGENT_CONSENT, &body, &mut cx);
}

/// I12: each AI connection session gets its own prompt; Escape answers
/// "Don't Allow", a button answers with its grant, a cancelled session's
/// prompt goes away unanswered, and the taskbar robot ends every session.
#[test]
fn agent_consent_prompts_answer_once_per_session() {
    let mut shell = test_shell("agent-consent");
    agent_consent_event(&mut shell, 3, "claude", true);
    agent_consent_event(&mut shell, 3, "claude", true);
    agent_consent_event(&mut shell, 4, "other", false);
    agent_consent_event(&mut shell, 5, "third", true);
    assert_eq!(shell.agent_prompts.len(), 3, "one prompt per session");
    // The prompt is the person's alone: its window is private, so no agent
    // ever reads or answers it.
    let mut tree = crystal_ui::tree::Tree::new();
    tree.reconcile(shell.modal_view());
    assert!(crystal_ui::a11y::root_private(&tree));

    let mut cx = UpdateCx::detached(TASKBAR);
    shell.on_protocol(
        protocol::SHELL_EVT_AGENT_CONSENT_CANCEL,
        &4u32.to_ne_bytes(),
        &mut cx,
    );
    assert_eq!(shell.agent_prompts.len(), 2);
    assert!(
        cx.shell_requests().is_empty(),
        "a cancelled prompt is not answered"
    );

    let mut cx = UpdateCx::detached(MODAL);
    shell.on_key(
        MODAL,
        &KeyEvent::new(1, true, crystal_ui::event::Modifiers::default()),
        &mut cx,
    );
    let answer = |cx: &UpdateCx| -> Vec<(u16, Vec<WireArg>)> {
        cx.shell_requests()
            .into_iter()
            .filter(|(op, _)| *op == protocol::SHELL_REQ_AGENT_CONSENT_ANSWER)
            .collect()
    };
    assert_eq!(
        answer(&cx),
        [(
            protocol::SHELL_REQ_AGENT_CONSENT_ANSWER,
            vec![WireArg::Uint(3), WireArg::Uint(0)]
        )]
    );

    let mut cx = UpdateCx::detached(MODAL);
    shell.update(
        Msg::AgentConsent(crate::agent_consent::ConsentMsg::Control),
        &mut cx,
    );
    assert_eq!(
        answer(&cx),
        [(
            protocol::SHELL_REQ_AGENT_CONSENT_ANSWER,
            vec![WireArg::Uint(5), WireArg::Uint(2)]
        )]
    );
    assert!(shell.agent_prompts.is_empty());

    let mut cx = UpdateCx::detached(TASKBAR);
    shell.update(Msg::EndAgentSessions, &mut cx);
    assert_eq!(
        cx.shell_requests(),
        [(protocol::SHELL_REQ_END_AGENT_SESSIONS, Vec::new())]
    );
}
