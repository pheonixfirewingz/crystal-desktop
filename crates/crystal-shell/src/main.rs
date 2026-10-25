//! Trusted Crystal desktop shell process.
mod pulse;

use crystal_sys::fd::{AsFd, FromRawFd, RawFd};
use crystal_sys::net::UnixStream;
use crystal_wayland::{Arguments, Connection, Reader};
use std::io::Write;

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const SHELL: u32 = 4;
const COMPOSITOR: u32 = 5;
const SHM: u32 = 6;
const WALLPAPER: u32 = 7;
const PANEL: u32 = 8;
const LAUNCHER: u32 = 9;
const DESKTOP: u32 = 10;
const SEAT: u32 = 11;
const POINTER: u32 = 12;
const NOTIFICATION: u32 = 13;
const TRAY_POPUP: u32 = 14;

#[derive(Debug)]
struct Window {
    client: u64,
    surface: u32,
    workspace: u32,
    minimized: bool,
    title: String,
    app_id: String,
    maximized: bool,
    fullscreen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelHit {
    Workspace(u32),
    Launcher,
    Dock(usize),
    Volume,
    Network,
    Battery,
    Clock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayKind {
    Sound,
    Network,
    Battery,
}

fn panel_hit(x: i32, y: i32, width: u32) -> Option<PanelHit> {
    if !(0..48).contains(&y) || x < 0 || x >= width as i32 {
        return None;
    }
    if (12..=68).contains(&x) {
        let index = ((x - 12) / 18).clamp(0, 2) as u32;
        return Some(PanelHit::Workspace(index));
    }
    let dock_x = width.saturating_sub(156) as i32 / 2;
    if x >= dock_x && x < dock_x + 156 {
        let relative = x - dock_x;
        let slot = relative / 40;
        if relative % 40 < 36 {
            return Some(if slot == 0 {
                PanelHit::Launcher
            } else {
                PanelHit::Dock((slot - 1) as usize)
            });
        }
    }
    let clock_x = width.saturating_sub(72) as i32;
    let battery_x = clock_x - 32;
    let network_x = battery_x - 32;
    let volume_x = network_x - 32;
    if x >= clock_x {
        Some(PanelHit::Clock)
    } else if x >= battery_x {
        Some(PanelHit::Battery)
    } else if x >= network_x {
        Some(PanelHit::Network)
    } else if x >= volume_x {
        Some(PanelHit::Volume)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AppEntry {
    name: String,
    command: Vec<String>,
    icon: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShellNotification {
    id: u32,
    summary: String,
    body: String,
    progress: Option<u8>,
}

#[derive(Default)]
struct DesktopInteraction {
    positions: Vec<(i32, i32)>,
    selected: std::collections::HashSet<usize>,
    dragging: Option<(usize, i32, i32)>,
    lasso: Option<((i32, i32), (i32, i32))>,
    context_menu: Option<(i32, i32, Option<usize>)>,
}

impl DesktopInteraction {
    fn ensure_layout(&mut self, count: usize, height: u32) {
        let rows = (height.saturating_sub(24) / 76).max(1);
        while self.positions.len() < count.min(8) {
            let index = self.positions.len() as u32;
            self.positions.push((
                24 + (index / rows) as i32 * 92,
                24 + (index % rows) as i32 * 76,
            ));
        }
        self.positions.truncate(count.min(8));
        self.selected.retain(|index| *index < self.positions.len());
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.positions
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, position)| {
                (x >= position.0 && x < position.0 + 60 && y >= position.1 && y < position.1 + 68)
                    .then_some(index)
            })
    }

    fn update_lasso_selection(&mut self) {
        let Some((start, end)) = self.lasso else {
            return;
        };
        let left = start.0.min(end.0);
        let right = start.0.max(end.0);
        let top = start.1.min(end.1);
        let bottom = start.1.max(end.1);
        self.selected = self
            .positions
            .iter()
            .enumerate()
            .filter_map(|(index, (x, y))| {
                (*x < right && *x + 60 > left && *y < bottom && *y + 68 > top).then_some(index)
            })
            .collect();
    }
}

#[derive(Clone, Debug)]
struct Fade {
    from: f32,
    target: bool,
    started: std::time::Instant,
    duration: std::time::Duration,
}

impl Fade {
    fn settled(visible: bool) -> Self {
        Self {
            from: if visible { 1.0 } else { 0.0 },
            target: visible,
            started: std::time::Instant::now(),
            duration: std::time::Duration::ZERO,
        }
    }

    fn value(&self, now: std::time::Instant, enabled: bool) -> f32 {
        if !enabled || self.duration.is_zero() {
            return if self.target { 1.0 } else { 0.0 };
        }
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let progress = (elapsed / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        let target = if self.target { 1.0 } else { 0.0 };
        self.from + (target - self.from) * eased
    }

    fn set_target(&mut self, visible: bool, now: std::time::Instant, enabled: bool) {
        if self.target == visible {
            return;
        }
        self.from = self.value(now, enabled);
        self.target = visible;
        self.started = now;
        self.duration = if enabled {
            std::time::Duration::from_millis(180)
        } else {
            std::time::Duration::ZERO
        };
    }

    fn animating(&self, now: std::time::Instant, enabled: bool) -> bool {
        enabled && now.saturating_duration_since(self.started) < self.duration
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fd: RawFd = std::env::var("CRYSTAL_SHELL_FD")?.parse()?;
    // SAFETY: crystal-comp passes unique ownership of this inherited descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    let mut connection = Connection::from_stream(stream)?;
    connection.set_read_timeout(Some(std::time::Duration::from_millis(16)))?;
    connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
    connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;

    let mut shell_global = None;
    let mut compositor_global = None;
    let mut shm_global = None;
    let mut seat_global = None;
    loop {
        let message = connection.receive()?;
        match (message.sender_id, message.opcode) {
            (REGISTRY, 0) => {
                let mut reader = Reader::new(&message.body);
                let name = reader.uint()?;
                let interface = reader.string()?;
                let version = reader.uint()?;
                if interface == "crystal_shell_v1" && version >= 1 {
                    shell_global = Some(name);
                } else if interface == "wl_compositor" && version >= 1 {
                    compositor_global = Some(name);
                } else if interface == "wl_shm" && version >= 1 {
                    shm_global = Some(name);
                } else if interface == "wl_seat" && version >= 1 {
                    seat_global = Some(name);
                }
            }
            (SYNC, 0) => break,
            _ => {}
        }
    }
    let global = shell_global.ok_or("trusted shell global was not advertised")?;
    connection.send(
        REGISTRY,
        0,
        Arguments::new()
            .uint(global)
            .string("crystal_shell_v1")
            .uint(1)
            .new_id(SHELL),
    )?;
    connection.send(
        REGISTRY,
        0,
        Arguments::new()
            .uint(seat_global.ok_or("wl_seat is unavailable")?)
            .string("wl_seat")
            .uint(7)
            .new_id(SEAT),
    )?;
    connection.send(SEAT, 0, Arguments::new().new_id(POINTER))?;
    connection.send(
        REGISTRY,
        0,
        Arguments::new()
            .uint(compositor_global.ok_or("wl_compositor is unavailable")?)
            .string("wl_compositor")
            .uint(4)
            .new_id(COMPOSITOR),
    )?;
    connection.send(
        REGISTRY,
        0,
        Arguments::new()
            .uint(shm_global.ok_or("wl_shm is unavailable")?)
            .string("wl_shm")
            .uint(1)
            .new_id(SHM),
    )?;
    connection.send(COMPOSITOR, 0, Arguments::new().new_id(WALLPAPER))?;
    connection.send(COMPOSITOR, 0, Arguments::new().new_id(PANEL))?;
    connection.send(COMPOSITOR, 0, Arguments::new().new_id(LAUNCHER))?;
    connection.send(COMPOSITOR, 0, Arguments::new().new_id(DESKTOP))?;
    connection.send(COMPOSITOR, 0, Arguments::new().new_id(NOTIFICATION))?;
    connection.send(COMPOSITOR, 0, Arguments::new().new_id(TRAY_POPUP))?;
    connection.send(SHELL, 6, Arguments::new().object(WALLPAPER).uint(0))?;
    connection.send(SHELL, 6, Arguments::new().object(DESKTOP).uint(1))?;
    connection.send(SHELL, 6, Arguments::new().object(PANEL).uint(2))?;
    connection.send(SHELL, 6, Arguments::new().object(LAUNCHER).uint(3))?;
    connection.send(SHELL, 6, Arguments::new().object(NOTIFICATION).uint(4))?;
    connection.send(SHELL, 6, Arguments::new().object(TRAY_POPUP).uint(5))?;
    connection.send(SHELL, 7, Arguments::new().uint(3).uint(48))?;
    connection.send(SHELL, 8, Arguments::new())?;

    let deterministic = std::env::var_os("CRYSTAL_DETERMINISTIC").is_some();
    let mut windows = Vec::new();
    let apps = discover_apps();
    eprintln!("crystal-shell: discovered {} applications", apps.len());
    let (mut config_store, config_error) =
        crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(config_store.path())?;
    let mut output_size: (u32, u32) = (0, 0);
    let mut next_id = 32;
    let mut buffers = std::collections::HashSet::new();
    let mut launcher_mapped = false;
    let animations_forced_off = std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some();
    let mut launcher_fade = Fade::settled(false);
    let mut launcher_query_state = String::new();
    let mut launcher_selection_state = 0usize;
    let mut last_activation = 0;
    let mut active_workspace = 0;
    let mut focused_window = (0u64, 0u32);
    let mut pointer_surface = 0;
    let mut pointer_position = (0, 0);
    let mut panel_hover = None;
    let mut desktop = DesktopInteraction::default();
    let mut startup_desktop_menu_pending = std::env::var_os("CRYSTAL_OPEN_DESKTOP_MENU").is_some();
    let mut startup_tray_popup_pending =
        std::env::var("CRYSTAL_OPEN_TRAY_POPUP")
            .ok()
            .map(|value| match value.as_str() {
                "network" => TrayKind::Network,
                "battery" => TrayKind::Battery,
                _ => TrayKind::Sound,
            });
    let mut last_desktop_click: Option<(usize, std::time::Instant)> = None;
    let mut panel_status = PanelStatus::read();
    let mut status_refreshed = std::time::Instant::now();
    let mut notifications = std::env::var("CRYSTAL_STARTUP_NOTIFICATIONS")
        .ok()
        .map(|value| {
            value
                .split('\u{1f}')
                .filter(|summary| !summary.is_empty())
                .take(4)
                .enumerate()
                .map(|(index, summary)| ShellNotification {
                    id: 0,
                    summary: summary.to_owned(),
                    body: "Crystal system notification".into(),
                    progress: Some([68, 100, 42, 85][index]),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Some(error) = config_error {
        notifications.push(ShellNotification {
            id: u32::MAX,
            summary: format!("Invalid Crystal configuration: {error}"),
            body: "The last valid configuration remains active.".into(),
            progress: None,
        });
    }
    let mut notification_mapped = false;
    let mut tray_popup_mapped = false;
    let mut tray_popup_kind = TrayKind::Sound;
    let mut notification_dirty = !notifications.is_empty();
    let (notification_sender, notification_receiver) = std::sync::mpsc::channel();
    let mut dbus_thread = if deterministic {
        None
    } else {
        Some(crystal_dbus::spawn_notification_service(
            notification_sender,
        ))
    };
    loop {
        if output_size.0 > 0 && status_refreshed.elapsed() >= std::time::Duration::from_secs(10) {
            panel_status = PanelStatus::read();
            status_refreshed = std::time::Instant::now();
            let panel_height = output_size.1.min(48);
            buffers.insert(commit_pixels(
                &mut connection,
                PANEL,
                output_size.0,
                panel_height,
                &panel_pixels(
                    output_size.0,
                    panel_height,
                    active_workspace,
                    &windows,
                    focused_window,
                    config_store.current().theme,
                    &panel_status,
                    panel_hover,
                ),
                &mut next_id,
            )?);
        }
        if config_watcher.changed()? {
            match config_store.reload() {
                Ok(changed) => {
                    notifications.retain(|notification| notification.id != u32::MAX);
                    notification_dirty = true;
                    if changed && output_size.0 > 0 {
                        buffers.insert(commit_pixels(
                            &mut connection,
                            WALLPAPER,
                            output_size.0,
                            output_size.1,
                            &wallpaper_pixels(
                                output_size.0,
                                output_size.1,
                                config_store.current().theme,
                                config_store.current().wallpaper.as_deref(),
                            ),
                            &mut next_id,
                        )?);
                        let panel_height = output_size.1.min(48);
                        buffers.insert(commit_pixels(
                            &mut connection,
                            PANEL,
                            output_size.0,
                            panel_height,
                            &panel_pixels(
                                output_size.0,
                                panel_height,
                                active_workspace,
                                &windows,
                                focused_window,
                                config_store.current().theme,
                                &panel_status,
                                panel_hover,
                            ),
                            &mut next_id,
                        )?);
                    }
                }
                Err(error) => {
                    if let Some(notification) = notifications
                        .iter_mut()
                        .find(|notification| notification.id == u32::MAX)
                    {
                        notification.summary = format!("Invalid Crystal configuration: {error}");
                    } else {
                        notifications.push(ShellNotification {
                            id: u32::MAX,
                            summary: format!("Invalid Crystal configuration: {error}"),
                            body: "The last valid configuration remains active.".into(),
                            progress: None,
                        });
                    }
                    notification_dirty = true;
                }
            }
        }
        while let Ok(event) = notification_receiver.try_recv() {
            match event {
                crystal_dbus::NotificationEvent::Show {
                    id,
                    summary,
                    body,
                    progress,
                } => {
                    if let Some(existing) = notifications
                        .iter_mut()
                        .find(|notification| notification.id == id)
                    {
                        existing.summary = summary;
                        existing.body = body;
                        existing.progress = progress;
                    } else {
                        if notifications.len() == 4 {
                            notifications.remove(0);
                        }
                        notifications.push(ShellNotification {
                            id,
                            summary,
                            body,
                            progress,
                        });
                    }
                }
                crystal_dbus::NotificationEvent::Close { id } => {
                    notifications.retain(|notification| notification.id != id);
                }
            }
            notification_dirty = true;
        }
        if notification_dirty && output_size.0 > 0 {
            notification_mapped = commit_notification_stack(
                &mut connection,
                &mut buffers,
                &mut next_id,
                output_size,
                &notifications,
                notification_mapped,
            )?;
            notification_dirty = false;
        }
        let now = std::time::Instant::now();
        let animations_enabled = config_store.current().animations && !animations_forced_off;
        if output_size.0 > 0 && launcher_fade.animating(now, animations_enabled) {
            let matches = matching_apps(&apps, &launcher_query_state);
            let selection = launcher_selection_state.min(matches.len().saturating_sub(1));
            let opacity = (launcher_fade.value(now, animations_enabled) * 255.0).round() as u8;
            buffers.insert(commit_pixels(
                &mut connection,
                LAUNCHER,
                output_size.0,
                output_size.1,
                &launcher_pixels(
                    output_size.0,
                    output_size.1,
                    &matches,
                    selection,
                    &launcher_query_state,
                    config_store.current().theme,
                    opacity,
                ),
                &mut next_id,
            )?);
            launcher_mapped = true;
        } else if !launcher_fade.duration.is_zero() {
            if launcher_fade.target {
                let matches = matching_apps(&apps, &launcher_query_state);
                let selection = launcher_selection_state.min(matches.len().saturating_sub(1));
                buffers.insert(commit_pixels(
                    &mut connection,
                    LAUNCHER,
                    output_size.0,
                    output_size.1,
                    &launcher_pixels(
                        output_size.0,
                        output_size.1,
                        &matches,
                        selection,
                        &launcher_query_state,
                        config_store.current().theme,
                        255,
                    ),
                    &mut next_id,
                )?);
                launcher_mapped = true;
            } else if launcher_mapped {
                connection.send(LAUNCHER, 1, Arguments::new().object(0).int(0).int(0))?;
                connection.send(LAUNCHER, 6, Arguments::new())?;
                launcher_mapped = false;
            }
            launcher_fade = Fade::settled(launcher_fade.target);
        }
        if dbus_thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
            && let Some(thread) = dbus_thread.take()
            && let Ok(Err(error)) = thread.join()
        {
            eprintln!("crystal-shell: notification service unavailable: {error}");
        }
        let message = match connection.receive() {
            Ok(message) => message,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if message.opcode == 0 && buffers.remove(&message.sender_id) {
            connection.send(message.sender_id, 0, Arguments::new())?;
            continue;
        }
        if message.sender_id == POINTER {
            let mut reader = Reader::new(&message.body);
            match message.opcode {
                0 => {
                    let _serial = reader.uint()?;
                    pointer_surface = reader.uint()?;
                    pointer_position = (reader.int()? / 256, reader.int()? / 256);
                }
                1 => {
                    let left_panel = pointer_surface == PANEL && panel_hover.is_some();
                    pointer_surface = 0;
                    panel_hover = None;
                    if left_panel && output_size.0 > 0 {
                        buffers.insert(commit_panel(
                            &mut connection,
                            &mut next_id,
                            output_size,
                            active_workspace,
                            &windows,
                            focused_window,
                            config_store.current().theme,
                            &panel_status,
                            None,
                        )?);
                    }
                }
                2 => {
                    let _time = reader.uint()?;
                    pointer_position = (reader.int()? / 256, reader.int()? / 256);
                    if pointer_surface == PANEL {
                        let hover =
                            panel_hit(pointer_position.0, pointer_position.1, output_size.0);
                        if hover != panel_hover {
                            panel_hover = hover;
                            buffers.insert(commit_panel(
                                &mut connection,
                                &mut next_id,
                                output_size,
                                active_workspace,
                                &windows,
                                focused_window,
                                config_store.current().theme,
                                &panel_status,
                                panel_hover,
                            )?);
                        }
                    } else if pointer_surface == DESKTOP {
                        let mut changed = false;
                        if let Some((index, offset_x, offset_y)) = desktop.dragging
                            && let Some(position) = desktop.positions.get_mut(index)
                        {
                            position.0 = (pointer_position.0 - offset_x)
                                .clamp(0, output_size.0.saturating_sub(60) as i32);
                            position.1 = (pointer_position.1 - offset_y)
                                .clamp(0, output_size.1.saturating_sub(48 + 68) as i32);
                            changed = true;
                        }
                        if let Some((start, _)) = desktop.lasso {
                            desktop.lasso = Some((start, pointer_position));
                            desktop.update_lasso_selection();
                            changed = true;
                        }
                        if changed {
                            buffers.insert(commit_desktop(
                                &mut connection,
                                &mut next_id,
                                output_size,
                                &apps,
                                &desktop,
                            )?);
                        }
                    }
                }
                3 => {
                    let _serial = reader.uint()?;
                    let _time = reader.uint()?;
                    let button = reader.uint()?;
                    let pressed = reader.uint()? == 1;
                    if pointer_surface == DESKTOP && matches!(button, 0x110 | 0x111) {
                        desktop.ensure_layout(apps.len(), output_size.1.saturating_sub(48).max(1));
                        if button == 0x111 && pressed {
                            let target = desktop.hit(pointer_position.0, pointer_position.1);
                            if let Some(index) = target {
                                desktop.selected.clear();
                                desktop.selected.insert(index);
                            }
                            desktop.context_menu =
                                Some((pointer_position.0, pointer_position.1, target));
                            desktop.dragging = None;
                            desktop.lasso = None;
                        } else if button == 0x110 && pressed {
                            if let Some((menu_x, menu_y, target)) = desktop.context_menu.take() {
                                match desktop_menu_action(
                                    pointer_position,
                                    (menu_x, menu_y),
                                    output_size,
                                ) {
                                    Some(0) => {
                                        if let Some(app) = target.and_then(|index| apps.get(index))
                                            && let Err(error) = launch_app(app)
                                        {
                                            eprintln!(
                                                "crystal-shell: failed to launch {}: {error}",
                                                app.name
                                            );
                                        }
                                    }
                                    Some(1) => align_desktop_to_grid(&mut desktop),
                                    Some(2) => {
                                        desktop.positions.clear();
                                        desktop.ensure_layout(
                                            apps.len(),
                                            output_size.1.saturating_sub(48).max(1),
                                        );
                                    }
                                    _ => {}
                                }
                            } else if let Some(index) =
                                desktop.hit(pointer_position.0, pointer_position.1)
                            {
                                desktop.selected.clear();
                                desktop.selected.insert(index);
                                let position = desktop.positions[index];
                                desktop.dragging = Some((
                                    index,
                                    pointer_position.0 - position.0,
                                    pointer_position.1 - position.1,
                                ));
                                desktop.lasso = None;
                                let now = std::time::Instant::now();
                                let double_click =
                                    last_desktop_click.is_some_and(|(previous, time)| {
                                        previous == index
                                            && now.duration_since(time)
                                                <= std::time::Duration::from_millis(500)
                                    });
                                last_desktop_click = Some((index, now));
                                if double_click && let Some(app) = apps.get(index) {
                                    if let Err(error) = launch_app(app) {
                                        eprintln!(
                                            "crystal-shell: failed to launch {}: {error}",
                                            app.name
                                        );
                                    }
                                    last_desktop_click = None;
                                }
                            } else {
                                desktop.selected.clear();
                                desktop.dragging = None;
                                desktop.lasso = Some((pointer_position, pointer_position));
                                last_desktop_click = None;
                            }
                        } else if button == 0x110 {
                            if let Some((index, _, _)) = desktop.dragging.take()
                                && let Some(position) = desktop.positions.get_mut(index)
                            {
                                position.0 = snap_4(position.0);
                                position.1 = snap_4(position.1);
                            }
                            desktop.lasso = None;
                        }
                        buffers.insert(commit_desktop(
                            &mut connection,
                            &mut next_id,
                            output_size,
                            &apps,
                            &desktop,
                        )?);
                    } else if pointer_surface == PANEL && button == 0x110 && pressed {
                        match panel_hit(pointer_position.0, pointer_position.1, output_size.0) {
                            Some(PanelHit::Workspace(workspace)) => {
                                connection.send(SHELL, 9, Arguments::new().uint(workspace))?
                            }
                            Some(PanelHit::Launcher) => {
                                connection.send(SHELL, 10, Arguments::new())?
                            }
                            Some(PanelHit::Dock(index)) => {
                                let app_ids =
                                    ["crystal.onyx", "crystal.lattice", "crystal.refract"];
                                if let Some(app_id) = app_ids.get(index) {
                                    if let Some(window) =
                                        windows.iter().find(|window| window.app_id == *app_id)
                                    {
                                        let opcode = if (window.client, window.surface)
                                            == focused_window
                                            && !window.minimized
                                        {
                                            1
                                        } else {
                                            0
                                        };
                                        connection.send(
                                            SHELL,
                                            opcode,
                                            Arguments::new()
                                                .uint(window.client as u32)
                                                .uint((window.client >> 32) as u32)
                                                .uint(window.surface),
                                        )?;
                                    } else if let Some(app) = apps.iter().find(|app| {
                                        app.command.first().is_some_and(|command| {
                                            command
                                                .contains(app_id.rsplit('.').next().unwrap_or(""))
                                        })
                                    }) {
                                        launch_app(app)?;
                                    }
                                }
                            }
                            Some(PanelHit::Volume | PanelHit::Network | PanelHit::Battery) => {
                                let requested_kind = match panel_hit(
                                    pointer_position.0,
                                    pointer_position.1,
                                    output_size.0,
                                ) {
                                    Some(PanelHit::Network) => TrayKind::Network,
                                    Some(PanelHit::Battery) => TrayKind::Battery,
                                    _ => TrayKind::Sound,
                                };
                                if tray_popup_mapped && tray_popup_kind == requested_kind {
                                    connection.send(
                                        TRAY_POPUP,
                                        1,
                                        Arguments::new().object(0).int(0).int(0),
                                    )?;
                                    connection.send(TRAY_POPUP, 6, Arguments::new())?;
                                    tray_popup_mapped = false;
                                    continue;
                                }
                                tray_popup_kind = requested_kind;
                                let (popup_width, popup_height) = tray_popup_size(tray_popup_kind);
                                buffers.insert(commit_pixels(
                                    &mut connection,
                                    TRAY_POPUP,
                                    popup_width,
                                    popup_height,
                                    &tray_popup_pixels(
                                        popup_width,
                                        popup_height,
                                        tray_popup_kind,
                                        &panel_status,
                                    ),
                                    &mut next_id,
                                )?);
                                tray_popup_mapped = true;
                            }
                            _ => {}
                        }
                    } else if pointer_surface == TRAY_POPUP && button == 0x110 && pressed {
                        if tray_popup_kind == TrayKind::Sound && pointer_position.1 >= 88 {
                            if let Some(audio) = panel_status.audio.as_ref() {
                                pulse::set_muted(audio, !audio.muted)?;
                            }
                            panel_status = PanelStatus::read();
                            let (popup_width, popup_height) = tray_popup_size(tray_popup_kind);
                            buffers.insert(commit_pixels(
                                &mut connection,
                                TRAY_POPUP,
                                popup_width,
                                popup_height,
                                &tray_popup_pixels(
                                    popup_width,
                                    popup_height,
                                    tray_popup_kind,
                                    &panel_status,
                                ),
                                &mut next_id,
                            )?);
                        } else {
                            connection.send(
                                TRAY_POPUP,
                                1,
                                Arguments::new().object(0).int(0).int(0),
                            )?;
                            connection.send(TRAY_POPUP, 6, Arguments::new())?;
                            tray_popup_mapped = false;
                        }
                    } else if pointer_surface == NOTIFICATION && button == 0x110 && pressed {
                        let index = (pointer_position.1.max(0) as usize / 92)
                            .min(notifications.len().saturating_sub(1));
                        if !notifications.is_empty() {
                            notifications.remove(index);
                        }
                        if notifications.is_empty() {
                            connection.send(
                                NOTIFICATION,
                                1,
                                Arguments::new().object(0).int(0).int(0),
                            )?;
                            connection.send(NOTIFICATION, 6, Arguments::new())?;
                            notification_mapped = false;
                        } else {
                            let notification_width = output_size.0.saturating_sub(32).clamp(1, 320);
                            let notification_height = (notifications.len() as u32 * 92)
                                .saturating_sub(4)
                                .min(output_size.1.saturating_sub(32))
                                .max(1);
                            buffers.insert(commit_pixels(
                                &mut connection,
                                NOTIFICATION,
                                notification_width,
                                notification_height,
                                &notification_pixels(
                                    notification_width,
                                    notification_height,
                                    &notifications,
                                ),
                                &mut next_id,
                            )?);
                        }
                    }
                }
                4 => {
                    let _time = reader.uint()?;
                    let axis = reader.uint()?;
                    let value = reader.int()? / 256;
                    if pointer_surface == PANEL
                        && axis == 0
                        && value != 0
                        && audio_hit(pointer_position.0, output_size.0, &panel_status)
                    {
                        if let Some(audio) = panel_status.audio.as_ref()
                            && let Err(error) =
                                pulse::adjust_volume(audio, if value < 0 { 5 } else { -5 })
                        {
                            eprintln!("crystal-shell: failed to change volume: {error}");
                        }
                        panel_status = PanelStatus::read();
                        buffers.insert(commit_panel(
                            &mut connection,
                            &mut next_id,
                            output_size,
                            active_workspace,
                            &windows,
                            focused_window,
                            config_store.current().theme,
                            &panel_status,
                            panel_hover,
                        )?);
                    }
                }
                _ => {}
            }
            continue;
        }
        if message.sender_id != SHELL {
            continue;
        }
        match message.opcode {
            0 => windows.clear(),
            1 => {
                let mut reader = Reader::new(&message.body);
                let client = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                windows.push(Window {
                    client,
                    surface: reader.uint()?,
                    workspace: reader.uint()?,
                    minimized: reader.uint()? != 0,
                    title: reader.string()?.to_owned(),
                    app_id: reader.string()?.to_owned(),
                    maximized: reader.uint()? != 0,
                    fullscreen: reader.uint()? != 0,
                });
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let workspace = reader.uint()?;
                active_workspace = workspace;
                let focus = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let focus_surface = reader.uint()?;
                focused_window = (focus, focus_surface);
                let width = reader.uint()?;
                let height = reader.uint()?;
                let launcher_visible = reader.uint()? != 0;
                let new_launcher_query = reader.string()?.to_owned();
                let new_launcher_selection = reader.uint()?;
                let activation = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let matches = matching_apps(&apps, &new_launcher_query);
                let effective_selection =
                    new_launcher_selection.min(matches.len().saturating_sub(1) as u32) as usize;
                launcher_fade.set_target(
                    launcher_visible,
                    std::time::Instant::now(),
                    animations_enabled,
                );
                if activation != 0 && activation != last_activation {
                    if let Some(app) = matches.get(effective_selection).copied()
                        && let Err(error) = launch_app(app)
                    {
                        eprintln!("crystal-shell: failed to launch {}: {error}", app.name);
                    }
                    last_activation = activation;
                }
                if output_size != (width, height) {
                    let desktop_height = height.saturating_sub(48).max(1);
                    desktop.ensure_layout(apps.len(), desktop_height);
                    if startup_desktop_menu_pending {
                        desktop.selected.clear();
                        let target = (!desktop.positions.is_empty()).then_some(0);
                        if target.is_some() {
                            desktop.selected.insert(0);
                        }
                        desktop.context_menu = Some((132, 112, target));
                        startup_desktop_menu_pending = false;
                    }
                    buffers.insert(commit_pixels(
                        &mut connection,
                        WALLPAPER,
                        width,
                        height,
                        &wallpaper_pixels(
                            width,
                            height,
                            config_store.current().theme,
                            config_store.current().wallpaper.as_deref(),
                        ),
                        &mut next_id,
                    )?);
                    buffers.insert(commit_pixels(
                        &mut connection,
                        DESKTOP,
                        width,
                        desktop_height,
                        &desktop_pixels(width, desktop_height, &apps, &desktop),
                        &mut next_id,
                    )?);
                    output_size = (width, height);
                }
                let panel_height = height.min(48);
                buffers.insert(commit_pixels(
                    &mut connection,
                    PANEL,
                    width,
                    panel_height,
                    &panel_pixels(
                        width,
                        panel_height,
                        workspace,
                        &windows,
                        focused_window,
                        config_store.current().theme,
                        &panel_status,
                        panel_hover,
                    ),
                    &mut next_id,
                )?);
                if let Some(kind) = startup_tray_popup_pending
                    && width > 0
                    && height > 0
                {
                    let (popup_width, popup_height) = tray_popup_size(kind);
                    buffers.insert(commit_pixels(
                        &mut connection,
                        TRAY_POPUP,
                        popup_width,
                        popup_height,
                        &tray_popup_pixels(popup_width, popup_height, kind, &panel_status),
                        &mut next_id,
                    )?);
                    tray_popup_kind = kind;
                    tray_popup_mapped = true;
                    startup_tray_popup_pending = None;
                }
                if !notifications.is_empty() {
                    let notification_width = width.saturating_sub(32).clamp(1, 320);
                    let notification_height = (notifications.len() as u32 * 92)
                        .saturating_sub(4)
                        .min(height.saturating_sub(32))
                        .max(1);
                    buffers.insert(commit_pixels(
                        &mut connection,
                        NOTIFICATION,
                        notification_width,
                        notification_height,
                        &notification_pixels(
                            notification_width,
                            notification_height,
                            &notifications,
                        ),
                        &mut next_id,
                    )?);
                    notification_mapped = true;
                } else if notification_mapped {
                    connection.send(NOTIFICATION, 1, Arguments::new().object(0).int(0).int(0))?;
                    connection.send(NOTIFICATION, 6, Arguments::new())?;
                    notification_mapped = false;
                }
                if launcher_visible {
                    if !animations_enabled {
                        buffers.insert(commit_pixels(
                            &mut connection,
                            LAUNCHER,
                            width,
                            height,
                            &launcher_pixels(
                                width,
                                height,
                                &matches,
                                effective_selection,
                                &new_launcher_query,
                                config_store.current().theme,
                                255,
                            ),
                            &mut next_id,
                        )?);
                    }
                    launcher_mapped = true;
                } else if launcher_mapped && !animations_enabled {
                    connection.send(LAUNCHER, 1, Arguments::new().object(0).int(0).int(0))?;
                    connection.send(LAUNCHER, 6, Arguments::new())?;
                    launcher_mapped = false;
                }
                launcher_query_state = new_launcher_query;
                launcher_selection_state = effective_selection;
                let visible = windows
                    .iter()
                    .filter(|window| window.workspace == workspace && !window.minimized)
                    .count();
                let focused_title = windows
                    .iter()
                    .find(|window| window.client == focus && window.surface == focus_surface)
                    .map_or("", |window| window.title.as_str());
                eprintln!(
                    "crystal-shell: ready workspace={} windows={} visible={} focus={focused_title}",
                    workspace + 1,
                    windows.len(),
                    visible
                );
            }
            _ => return Err("invalid crystal_shell_v1 event".into()),
        }
    }
}

fn commit_pixels(
    connection: &mut Connection,
    surface: u32,
    width: u32,
    height: u32,
    pixels: &[u32],
    next_id: &mut u32,
) -> Result<u32, Box<dyn std::error::Error>> {
    let pool = *next_id;
    let buffer = pool + 1;
    *next_id = buffer + 1;
    let mut file = memfd()?;
    let byte_len = width as usize * height as usize * 4;
    file.set_len(byte_len as u64)?;
    let mut bytes = Vec::with_capacity(byte_len);
    for pixel in pixels {
        bytes.extend(pixel.to_ne_bytes());
    }
    file.write_all(&bytes)?;
    connection.send_fd(
        SHM,
        0,
        Arguments::new().new_id(pool).int(byte_len as i32),
        file.as_fd(),
    )?;
    connection.send(
        pool,
        0,
        Arguments::new()
            .new_id(buffer)
            .int(0)
            .int(width as i32)
            .int(height as i32)
            .int((width * 4) as i32)
            .uint(u32::from(surface == WALLPAPER)),
    )?;
    connection.send(surface, 1, Arguments::new().object(buffer).int(0).int(0))?;
    connection.send(
        surface,
        2,
        Arguments::new()
            .int(0)
            .int(0)
            .int(width as i32)
            .int(height as i32),
    )?;
    connection.send(surface, 6, Arguments::new())?;
    connection.send(pool, 1, Arguments::new())?;
    Ok(buffer)
}

fn commit_desktop(
    connection: &mut Connection,
    next_id: &mut u32,
    output_size: (u32, u32),
    apps: &[AppEntry],
    desktop: &DesktopInteraction,
) -> Result<u32, Box<dyn std::error::Error>> {
    let height = output_size.1.saturating_sub(48).max(1);
    commit_pixels(
        connection,
        DESKTOP,
        output_size.0,
        height,
        &desktop_pixels(output_size.0, height, apps, desktop),
        next_id,
    )
}

fn snap_4(value: i32) -> i32 {
    ((value.max(0) + 2) / 4) * 4
}

fn align_desktop_to_grid(desktop: &mut DesktopInteraction) {
    let selected = if desktop.selected.is_empty() {
        (0..desktop.positions.len()).collect::<Vec<_>>()
    } else {
        desktop.selected.iter().copied().collect()
    };
    for index in selected {
        if let Some(position) = desktop.positions.get_mut(index) {
            position.0 = snap_4(position.0);
            position.1 = snap_4(position.1);
        }
    }
}

fn desktop_menu_action(
    pointer: (i32, i32),
    menu: (i32, i32),
    output_size: (u32, u32),
) -> Option<usize> {
    let height = output_size.1.saturating_sub(48).max(1);
    let x = menu.0.clamp(0, output_size.0.saturating_sub(184) as i32);
    let y = menu.1.clamp(0, height.saturating_sub(108) as i32);
    (pointer.0 >= x && pointer.0 < x + 184 && pointer.1 >= y && pointer.1 < y + 108)
        .then_some(((pointer.1 - y) / 36) as usize)
}

#[allow(clippy::too_many_arguments)]
fn commit_panel(
    connection: &mut Connection,
    next_id: &mut u32,
    output_size: (u32, u32),
    workspace: u32,
    windows: &[Window],
    focus: (u64, u32),
    theme: crystal_config::Theme,
    status: &PanelStatus,
    hover: Option<PanelHit>,
) -> Result<u32, Box<dyn std::error::Error>> {
    let height = output_size.1.min(48);
    commit_pixels(
        connection,
        PANEL,
        output_size.0,
        height,
        &panel_pixels(
            output_size.0,
            height,
            workspace,
            windows,
            focus,
            theme,
            status,
            hover,
        ),
        next_id,
    )
}

fn wallpaper_pixels(
    width: u32,
    height: u32,
    theme: crystal_config::Theme,
    wallpaper: Option<&str>,
) -> Vec<u32> {
    if let Some(wallpaper) = wallpaper {
        let path = expand_wallpaper_path(wallpaper);
        match crystal_renderer::open_png(&path) {
            Ok(image) => return crystal_renderer::scale_argb_cover(&image, width, height),
            Err(error) => eprintln!(
                "crystal-shell: cannot load wallpaper {}: {error}",
                path.display()
            ),
        }
    }
    let _ = theme;
    let bundled = include_bytes!("../../../web-demo/wallpaper.png");
    crystal_renderer::decode_png(std::io::Cursor::new(bundled.as_slice()))
        .map(|image| crystal_renderer::scale_argb_cover(&image, width, height))
        .unwrap_or_else(|_| vec![0xff0a_0b0f; width as usize * height as usize])
}

fn expand_wallpaper_path(value: &str) -> std::path::PathBuf {
    if let Some(relative) = value.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return std::path::PathBuf::from(home).join(relative);
    }
    std::path::PathBuf::from(value)
}

fn desktop_pixels(
    width: u32,
    height: u32,
    apps: &[AppEntry],
    desktop: &DesktopInteraction,
) -> Vec<u32> {
    let mut pixels = vec![0; width as usize * height as usize];
    let mut labels = crystal_client::Canvas::new(width, height, 0);
    for (index, &(icon_x, icon_y)) in desktop.positions.iter().enumerate() {
        let x = icon_x.max(0) as u32;
        let y = icon_y.max(0) as u32;
        fill_rect(
            &mut pixels,
            width,
            height,
            x + 4,
            y + 4,
            52,
            52,
            0x4010_1828,
        );
        fill_rect(
            &mut pixels,
            width,
            height,
            x,
            y,
            52,
            52,
            if desktop.selected.contains(&index) {
                0xff36_7690
            } else {
                0xff25_3150
            },
        );
        if let Some(icon) = apps
            .get(index)
            .and_then(|app| app.icon.as_deref())
            .and_then(app_icon)
        {
            blit_icon(&mut pixels, width, height, x + 4, y + 4, 44, &icon);
        }
        if let Some(app) = apps.get(index) {
            fill_rect(&mut pixels, width, height, x, y + 56, 84, 16, 0xa010_1828);
            labels.text(
                x as i32,
                y as i32 + 58,
                &truncate_label(&app.name, 13),
                0xffe2_e9f4,
                1,
            );
        }
    }
    overlay_nonzero(&mut pixels, labels.pixels());
    if let Some((start, end)) = desktop.lasso {
        let left = start.0.min(end.0).max(0) as u32;
        let top = start.1.min(end.1).max(0) as u32;
        let right = start.0.max(end.0).clamp(0, width as i32) as u32;
        let bottom = start.1.max(end.1).clamp(0, height as i32) as u32;
        fill_rect(
            &mut pixels,
            width,
            height,
            left,
            top,
            right.saturating_sub(left),
            1,
            0xff36_cff5,
        );
        fill_rect(
            &mut pixels,
            width,
            height,
            left,
            bottom.saturating_sub(1),
            right.saturating_sub(left),
            1,
            0xff36_cff5,
        );
        fill_rect(
            &mut pixels,
            width,
            height,
            left,
            top,
            1,
            bottom.saturating_sub(top),
            0xff36_cff5,
        );
        fill_rect(
            &mut pixels,
            width,
            height,
            right.saturating_sub(1),
            top,
            1,
            bottom.saturating_sub(top),
            0xff36_cff5,
        );
    }
    if let Some((menu_x, menu_y, _)) = desktop.context_menu {
        let menu_x = menu_x.clamp(0, width.saturating_sub(184) as i32);
        let menu_y = menu_y.clamp(0, height.saturating_sub(108) as i32);
        let mut menu = crystal_client::Canvas::new(184, 108, 0xff1d_2536);
        menu.fill_rect(0, 0, 3, 108, 0xff00_d4ff);
        menu.text(18, 20, "OPEN", 0xffe3_eaf6, 1);
        menu.text(18, 52, "ALIGN TO GRID", 0xffe3_eaf6, 1);
        menu.text(18, 84, "RESET LAYOUT", 0xffe3_eaf6, 1);
        for row in 0..108u32 {
            for column in 0..184u32 {
                let target_x = menu_x + column as i32;
                let target_y = menu_y + row as i32;
                if target_x >= 0
                    && target_y >= 0
                    && target_x < width as i32
                    && target_y < height as i32
                {
                    pixels[target_y as usize * width as usize + target_x as usize] =
                        menu.pixels()[row as usize * 184 + column as usize];
                }
            }
        }
    }
    pixels
}

fn overlay_nonzero(destination: &mut [u32], source: &[u32]) {
    for (destination, source) in destination.iter_mut().zip(source) {
        if source >> 24 != 0 {
            *destination = *source;
        }
    }
}

fn truncate_label(value: &str, maximum: usize) -> String {
    let mut label = value.chars().take(maximum).collect::<String>();
    if value.chars().count() > maximum && maximum > 1 {
        label.pop();
        label.push('…');
    }
    label
}

fn notification_pixels(width: u32, height: u32, notifications: &[ShellNotification]) -> Vec<u32> {
    let mut pixels = vec![0; width as usize * height as usize];
    if width == 0 || height == 0 {
        return pixels;
    }
    let mut labels = crystal_client::Canvas::new(width, height, 0);
    for (index, notification) in notifications.iter().enumerate() {
        let y = index as u32 * 92;
        let card_height = 88.min(height.saturating_sub(y));
        crystal_renderer::Canvas::new(&mut pixels, width, height).rounded_fill(
            crystal_renderer::Rect {
                x: 0,
                y: y as i32,
                width,
                height: card_height,
            },
            16,
            0xe014_1928,
        );
        fill_rect(
            &mut pixels,
            width,
            height,
            0,
            y,
            4.min(width),
            card_height,
            0xff36_cff5,
        );
        let text_limit = width.saturating_sub(56) as usize / 6;
        labels.text(
            20,
            y as i32 + 16,
            &truncate_label(&notification.summary, text_limit),
            0xffe8_eef8,
            1,
        );
        labels.text(
            20,
            y as i32 + 40,
            &truncate_label(&notification.body, text_limit),
            0xff9f_acc0,
            1,
        );
        if let Some(value) = notification.progress {
            let progress = width
                .saturating_sub(40)
                .saturating_mul(u32::from(value.min(100)))
                / 100;
            fill_rect(
                &mut pixels,
                width,
                height,
                20,
                y + card_height.saturating_sub(12),
                progress,
                3,
                0xff36_cff5,
            );
        }
        fill_rect(
            &mut pixels,
            width,
            height,
            width.saturating_sub(24),
            y + 12,
            10,
            10,
            0xff70_7890,
        );
    }
    overlay_nonzero(&mut pixels, labels.pixels());
    pixels
}

fn commit_notification_stack(
    connection: &mut Connection,
    buffers: &mut std::collections::HashSet<u32>,
    next_id: &mut u32,
    output_size: (u32, u32),
    notifications: &[ShellNotification],
    mapped: bool,
) -> Result<bool, Box<dyn std::error::Error>> {
    if notifications.is_empty() {
        if mapped {
            connection.send(NOTIFICATION, 1, Arguments::new().object(0).int(0).int(0))?;
            connection.send(NOTIFICATION, 6, Arguments::new())?;
        }
        return Ok(false);
    }
    let width = output_size.0.saturating_sub(32).clamp(1, 320);
    let height = (notifications.len() as u32 * 92)
        .saturating_sub(4)
        .min(output_size.1.saturating_sub(32))
        .max(1);
    buffers.insert(commit_pixels(
        connection,
        NOTIFICATION,
        width,
        height,
        &notification_pixels(width, height, notifications),
        next_id,
    )?);
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn panel_pixels(
    width: u32,
    height: u32,
    workspace: u32,
    windows: &[Window],
    focus: (u64, u32),
    theme: crystal_config::Theme,
    status: &PanelStatus,
    hover: Option<PanelHit>,
) -> Vec<u32> {
    let background = if theme == crystal_config::Theme::Light {
        0xd8c5_c9d0
    } else {
        0xd813_1624
    };
    let mut canvas = crystal_client::Canvas::new(width, height, background);
    if height == 0 {
        return canvas.into_pixels();
    }
    canvas.fill_rect(
        0,
        0,
        width,
        1,
        if theme == crystal_config::Theme::Light {
            0x1a00_0000
        } else {
            0x26ff_ffff
        },
    );
    let indicator_y = height / 2 - 3;
    for index in 0..3u32 {
        let active = index == workspace;
        let dot_width = if active { 14 } else { 6 };
        let start = 16 + index * 18;
        let color = if index == workspace {
            0xff00_d4ff
        } else {
            0xff4d_5568
        };
        if active || hover == Some(PanelHit::Workspace(index)) {
            canvas.fill_rect(
                start as i32 - 2,
                indicator_y as i32 - 2,
                18,
                10,
                0x3000_d4ff,
            );
        }
        canvas.fill_rect(start as i32, indicator_y as i32, dot_width, 6, color);
    }
    let dock_x = width.saturating_sub(156) / 2;
    for index in 0..4u32 {
        let x = dock_x + index * 40;
        let hovered = if index == 0 {
            hover == Some(PanelHit::Launcher)
        } else {
            hover == Some(PanelHit::Dock((index - 1) as usize))
        };
        canvas.fill_rect(
            x as i32,
            6,
            36,
            36,
            if hovered { 0x26ff_ffff } else { 0x0fff_ffff },
        );
        let (label, color) = match index {
            0 => ("◇", 0xff00_d4ff),
            1 => (">_", 0xff00_e676),
            2 => ("L", 0xffff_ab00),
            _ => ("R", 0xffb3_88ff),
        };
        canvas.text(
            x as i32 + if index == 1 { 9 } else { 14 },
            18,
            label,
            color,
            1,
        );
        if index > 0 {
            let app_id =
                ["crystal.onyx", "crystal.lattice", "crystal.refract"][(index - 1) as usize];
            let group = windows
                .iter()
                .filter(|window| window.app_id == app_id)
                .collect::<Vec<_>>();
            if !group.is_empty() {
                let active = group
                    .iter()
                    .any(|window| (window.client, window.surface) == focus);
                let elevated = group
                    .iter()
                    .any(|window| window.maximized || window.fullscreen);
                let marker_width = if active {
                    16
                } else if elevated {
                    10
                } else {
                    6
                };
                canvas.fill_rect(
                    (x + (36 - marker_width) / 2) as i32,
                    39,
                    marker_width,
                    3,
                    if active { 0xff00_d4ff } else { 0xff4d_5568 },
                );
            }
        }
    }
    let text_color = if theme == crystal_config::Theme::Light {
        0xff273247
    } else {
        0xffdce5f3
    };
    let clock_x = width.saturating_sub(72);
    let controls_x = clock_x.saturating_sub(96);
    for index in 0..3u32 {
        let hit = [PanelHit::Volume, PanelHit::Network, PanelHit::Battery][index as usize];
        canvas.fill_rect(
            (controls_x + index * 32) as i32,
            10,
            28,
            28,
            if hover == Some(hit) {
                0x26ff_ffff
            } else {
                0x0fff_ffff
            },
        );
    }
    canvas.text(
        controls_x as i32 + 8,
        20,
        if status.audio.as_ref().is_some_and(|a| a.muted) {
            "M"
        } else {
            "V"
        },
        text_color,
        1,
    );
    canvas.text(
        controls_x as i32 + 40,
        20,
        if status.network.is_some() { "N" } else { "-" },
        text_color,
        1,
    );
    canvas.text(controls_x as i32 + 72, 20, "B", text_color, 1);
    canvas.text(clock_x as i32 + 8, 12, &status.clock, text_color, 1);
    canvas.text(
        clock_x as i32 + 8,
        29,
        &status.date,
        if theme == crystal_config::Theme::Light {
            0xff4d5568
        } else {
            0xff9ba3b5
        },
        1,
    );
    canvas.into_pixels()
}

fn tray_popup_size(kind: TrayKind) -> (u32, u32) {
    match kind {
        TrayKind::Sound => (280, 132),
        TrayKind::Network => (280, 220),
        TrayKind::Battery => (280, 180),
    }
}

fn tray_popup_pixels(width: u32, height: u32, kind: TrayKind, status: &PanelStatus) -> Vec<u32> {
    let mut canvas = crystal_client::Canvas::new(width, height, 0xf014_1928);
    canvas.fill_rect(0, 0, 3, height, 0xff00_d4ff);
    match kind {
        TrayKind::Sound => {
            canvas.text(20, 18, "SOUND", 0xffe7_edf8, 1);
            canvas.text(20, 48, &status.audio_label(), 0xffb8_c3d5, 1);
            canvas.fill_rect(20, 74, width.saturating_sub(40), 4, 0xff22_2540);
            let level = status.audio.as_ref().map_or(0, |audio| audio.percent());
            canvas.fill_rect(
                20,
                74,
                width.saturating_sub(40) * level / 100,
                4,
                0xff00_d4ff,
            );
            canvas.text(
                20,
                102,
                if status.audio.as_ref().is_some_and(|audio| audio.muted) {
                    "[ ] MUTED"
                } else {
                    "[x] OUTPUT ENABLED"
                },
                0xffb8_c3d5,
                1,
            );
        }
        TrayKind::Network => {
            canvas.text(20, 18, "NETWORK", 0xffe7_edf8, 1);
            canvas.text(20, 48, "[x] WI-FI ENABLED", 0xffb8_c3d5, 1);
            canvas.fill_rect(16, 72, width.saturating_sub(32), 44, 0x26ff_ffff);
            canvas.text(
                28,
                84,
                status.network.as_deref().unwrap_or("NO CONNECTION"),
                0xffe7_edf8,
                1,
            );
            canvas.text(
                28,
                100,
                if status.network.is_some() {
                    "CONNECTED"
                } else {
                    "UNAVAILABLE"
                },
                0xff00_d4ff,
                1,
            );
            canvas.text(28, 132, "KNOWN NETWORK", 0xffb8_c3d5, 1);
            canvas.text(28, 160, "GUEST NETWORK    SECURED", 0xff9b_a3b5, 1);
            canvas.text(28, 188, "OPEN NETWORK     OPEN", 0xff9b_a3b5, 1);
        }
        TrayKind::Battery => {
            canvas.text(20, 18, "BATTERY", 0xffe7_edf8, 1);
            let value = status.battery.unwrap_or(0);
            canvas.fill_rect(20, 50, 56, 28, 0xff22_2540);
            canvas.fill_rect(24, 54, 48 * u32::from(value) / 100, 20, 0xff00_e676);
            canvas.text(92, 50, &format!("{value}%"), 0xffe7_edf8, 2);
            canvas.text(
                20,
                100,
                if status.battery.is_some() {
                    "POWER STATUS AVAILABLE"
                } else {
                    "NO BATTERY DETECTED"
                },
                0xffb8_c3d5,
                1,
            );
            canvas.text(20, 140, "[ ] POWER SAVER", 0xffb8_c3d5, 1);
        }
    }
    canvas.into_pixels()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PanelStatus {
    network: Option<String>,
    audio: Option<pulse::SinkState>,
    battery: Option<u8>,
    clock: String,
    date: String,
}

impl PanelStatus {
    fn read() -> Self {
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
            return Self {
                network: Some("WIFI CRYSTAL LAB".into()),
                audio: Some(pulse::SinkState {
                    index: 0,
                    name: "crystal.deterministic".into(),
                    volumes: vec![42_598, 42_598],
                    muted: false,
                }),
                battery: Some(87),
                clock: "09:41".into(),
                date: "JUL 21".into(),
            };
        }
        Self {
            network: network_status(),
            audio: pulse::read_default_sink().ok(),
            battery: battery_capacity(),
            clock: local_clock(),
            date: local_date(),
        }
    }

    #[cfg(test)]
    fn label(&self) -> String {
        format!(
            "{} {} {} {}",
            self.network.as_deref().unwrap_or("NET OFF"),
            self.audio_label(),
            self.battery
                .map(|capacity| format!("BAT {capacity}%"))
                .unwrap_or_else(|| "NO BAT".into()),
            self.clock
        )
    }

    fn audio_label(&self) -> String {
        self.audio.as_ref().map_or_else(
            || "NO AUDIO".into(),
            |audio| {
                if audio.muted {
                    format!("MUTE {}%", audio.percent())
                } else {
                    format!("VOL {}%", audio.percent())
                }
            },
        )
    }
}

fn audio_hit(x: i32, width: u32, _status: &PanelStatus) -> bool {
    panel_hit(x, 24, width) == Some(PanelHit::Volume)
}

fn network_status() -> Option<String> {
    wpa_supplicant_status().or_else(|| network_link_up().then(|| "NET".into()))
}

fn network_link_up() -> bool {
    std::fs::read_dir("/sys/class/net")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name() != "lo")
        .any(|entry| {
            std::fs::read_to_string(entry.path().join("operstate"))
                .is_ok_and(|state| state.trim() == "up")
        })
}

fn wpa_supplicant_status() -> Option<String> {
    let control_directory = std::env::var_os("CRYSTAL_WPA_CTRL")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/run/wpa_supplicant"));
    wpa_supplicant_status_in(&control_directory)
}

fn wpa_supplicant_status_in(control_directory: &std::path::Path) -> Option<String> {
    use crystal_sys::net::UnixDatagram;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SOCKET_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let interfaces = std::fs::read_dir(control_directory).ok()?;
    for interface in interfaces.filter_map(Result::ok) {
        if !interface
            .file_type()
            .is_ok_and(|kind| crystal_sys::fs::is_socket(&kind))
        {
            continue;
        }
        let control = interface.path();
        let sequence = SOCKET_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let local = std::env::temp_dir().join(format!(
            "crystal-wpa-{}-{sequence}.sock",
            std::process::id()
        ));
        let socket = match UnixDatagram::bind(&local) {
            Ok(socket) => socket,
            Err(_) => continue,
        };
        let _cleanup = SocketCleanup(local);
        socket
            .set_read_timeout(Some(std::time::Duration::from_millis(40)))
            .ok()?;
        if socket.connect(&control).is_err() || socket.send(b"STATUS").is_err() {
            continue;
        }
        let mut response = [0u8; 4096];
        let Ok(length) = socket.recv(&mut response) else {
            continue;
        };
        if let Some(status) = std::str::from_utf8(&response[..length])
            .ok()
            .and_then(parse_wpa_status)
        {
            return Some(status);
        }
    }
    None
}

fn parse_wpa_status(status: &str) -> Option<String> {
    status
        .lines()
        .any(|line| line == "wpa_state=COMPLETED")
        .then(|| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("ssid="))
                .filter(|ssid| !ssid.is_empty())
                .map_or_else(|| "WIFI".into(), |ssid| format!("WIFI {ssid}"))
        })
}

struct SocketCleanup(std::path::PathBuf);

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn battery_capacity() -> Option<u8> {
    std::fs::read_dir("/sys/class/power_supply")
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let kind = std::fs::read_to_string(entry.path().join("type")).ok()?;
            if kind.trim() != "Battery" {
                return None;
            }
            std::fs::read_to_string(entry.path().join("capacity"))
                .ok()?
                .trim()
                .parse::<u8>()
                .ok()
                .map(|capacity| capacity.min(100))
        })
}

fn local_clock() -> String {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return "09:41".into();
    }
    let Some(local) = crystal_sys::time::local_time() else {
        return "--:--".into();
    };
    format!("{:02}:{:02}", local.hour, local.minute)
}

fn local_date() -> String {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return "JUL 21".into();
    }
    let Some(local) = crystal_sys::time::local_time() else {
        return "--- --".into();
    };
    let months = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    let month = (local.month as usize)
        .checked_sub(1)
        .and_then(|index| months.get(index));
    format!("{} {:02}", month.unwrap_or(&"---"), local.day)
}

fn launcher_pixels(
    width: u32,
    height: u32,
    apps: &[&AppEntry],
    selection: usize,
    query: &str,
    theme: crystal_config::Theme,
    opacity: u8,
) -> Vec<u32> {
    let light = theme == crystal_config::Theme::Light;
    let mut pixels =
        vec![if light { 0xffe8_ecf3 } else { 0xff0d_1120 }; width as usize * height as usize];
    let card_width = width.min(480);
    let card_x = width.saturating_sub(card_width) / 2;
    let card_y = height.min(72);
    fill_rect(
        &mut pixels,
        width,
        height,
        card_x,
        card_y,
        card_width,
        44.min(height),
        if light { 0xffd2_d9e5 } else { 0xff22_2840 },
    );
    fill_rect(
        &mut pixels,
        width,
        height,
        card_x,
        card_y,
        4.min(card_width),
        44.min(height),
        0xff36_cff5,
    );
    let columns = 3u32;
    let tile = 80u32;
    let gap = 24u32;
    let grid_width = columns * tile + (columns - 1) * gap;
    let start_x = width.saturating_sub(grid_width) / 2;
    let start_y = card_y.saturating_add(84);
    let page_start = selection / 6 * 6;
    let count = apps.len().saturating_sub(page_start).min(6) as u32;
    let mut labels = crystal_client::Canvas::new(width, height, 0);
    labels.text(
        card_x as i32 + 20,
        card_y as i32 + 16,
        &format!("SEARCH: {query}"),
        if light { 0xff26_3247 } else { 0xffe7_edf8 },
        1,
    );
    for index in 0..count {
        let column = index % columns;
        let row = index / columns;
        fill_rect(
            &mut pixels,
            width,
            height,
            start_x + column * (tile + gap),
            start_y + row * (tile + gap),
            tile,
            tile,
            if index as usize == selection % 6 {
                if light { 0xff81_c8dc } else { 0xff36_7690 }
            } else {
                if light { 0xffbd_c7d8 } else { 0xff25_3150 }
            },
        );
        if let Some(icon) = apps
            .get(page_start + index as usize)
            .and_then(|app| app.icon.as_deref())
            .and_then(app_icon)
        {
            blit_icon(
                &mut pixels,
                width,
                height,
                start_x + column * (tile + gap) + 12,
                start_y + row * (tile + gap) + 12,
                48,
                &icon,
            );
        }
        if let Some(app) = apps.get(page_start + index as usize) {
            labels.text(
                (start_x + column * (tile + gap)) as i32,
                (start_y + row * (tile + gap) + 76) as i32,
                &truncate_label(&app.name, 14),
                if light { 0xff28_3247 } else { 0xffd7_e0ef },
                1,
            );
        }
    }
    overlay_nonzero(&mut pixels, labels.pixels());
    if opacity < u8::MAX {
        pixels.iter_mut().for_each(|pixel| {
            *pixel = fade_argb(*pixel, opacity);
        });
    }
    pixels
}

fn fade_argb(pixel: u32, opacity: u8) -> u32 {
    let opacity = u32::from(opacity);
    let scale = |component: u32| (component * opacity + 127) / 255;
    scale(pixel >> 24) << 24
        | scale(pixel >> 16 & 0xff) << 16
        | scale(pixel >> 8 & 0xff) << 8
        | scale(pixel & 0xff)
}

fn app_icon(name: &str) -> Option<std::sync::Arc<crystal_renderer::ArgbImage>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    static ICONS: OnceLock<Mutex<HashMap<String, Option<Arc<crystal_renderer::ArgbImage>>>>> =
        OnceLock::new();
    let icons = ICONS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(icon) = icons.lock().ok()?.get(name).cloned() {
        return icon;
    }
    let icon = load_app_icon(name).map(Arc::new);
    if let Ok(mut cache) = icons.lock() {
        cache.insert(name.to_owned(), icon.clone());
    }
    icon
}

fn load_app_icon(name: &str) -> Option<crystal_renderer::ArgbImage> {
    let requested = std::path::Path::new(name);
    if requested.is_absolute() {
        return (requested.extension().and_then(|value| value.to_str()) == Some("png"))
            .then(|| crystal_renderer::open_png(requested).ok())
            .flatten();
    }
    if requested.components().count() != 1 {
        return None;
    }
    let filename = if requested.extension().is_some() {
        name.to_owned()
    } else {
        format!("{name}.png")
    };
    let mut roots = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        roots.push(std::path::PathBuf::from(data_home));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(std::path::PathBuf::from(home).join(".local/share"));
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    roots.extend(std::env::split_paths(&data_dirs));
    const SIZES: [&str; 8] = [
        "64x64", "48x48", "128x128", "32x32", "256x256", "24x24", "16x16", "scalable",
    ];
    for root in roots {
        let icons = root.join("icons");
        let mut themes = vec![icons.join("hicolor")];
        if let Ok(entries) = std::fs::read_dir(&icons) {
            themes.extend(
                entries
                    .flatten()
                    .take(32)
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir()),
            );
        }
        for theme in themes {
            for size in SIZES {
                let candidate = theme.join(size).join("apps").join(&filename);
                if let Ok(icon) = crystal_renderer::open_png(&candidate) {
                    return Some(icon);
                }
            }
        }
        if let Ok(icon) = crystal_renderer::open_png(&root.join("pixmaps").join(&filename)) {
            return Some(icon);
        }
    }
    None
}

fn blit_icon(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    size: u32,
    icon: &crystal_renderer::ArgbImage,
) {
    let scaled = crystal_renderer::scale_argb_contain(icon, size, size);
    for source_y in 0..size.min(height.saturating_sub(y)) {
        for source_x in 0..size.min(width.saturating_sub(x)) {
            let source = scaled[(source_y * size + source_x) as usize];
            let destination = &mut pixels[((y + source_y) * width + x + source_x) as usize];
            *destination = crystal_renderer::over(source, *destination);
        }
    }
}

fn matching_apps<'a>(apps: &'a [AppEntry], query: &str) -> Vec<&'a AppEntry> {
    let query = query.trim().to_lowercase();
    apps.iter()
        .filter(|app| query.is_empty() || app.name.to_lowercase().contains(&query))
        .collect()
}

fn launch_app(app: &AppEntry) -> std::io::Result<()> {
    let Some((program, arguments)) = app.command.split_first() else {
        return Ok(());
    };
    std::process::Command::new(program)
        .args(arguments)
        .spawn()?;
    Ok(())
}

fn discover_apps() -> Vec<AppEntry> {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return vec![
            AppEntry {
                name: "Lattice Files".into(),
                command: vec!["crystal-lattice".into()],
                icon: None,
            },
            AppEntry {
                name: "Onyx Terminal".into(),
                command: vec!["crystal-onyx".into()],
                icon: None,
            },
            AppEntry {
                name: "Refract Settings".into(),
                command: vec!["crystal-refract".into()],
                icon: None,
            },
        ];
    }
    let mut directories = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        directories.push(std::path::PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME") {
        directories.push(std::path::PathBuf::from(home).join(".local/share/applications"));
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    directories.extend(std::env::split_paths(&data_dirs).map(|path| path.join("applications")));

    let mut seen = std::collections::HashSet::new();
    let mut apps = Vec::new();
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("desktop") {
                continue;
            }
            let Some(id) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let Ok(contents) = std::fs::read_to_string(path) else {
                continue;
            };
            if let Some(app) = parse_desktop_entry(&contents) {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|app| app.name.to_lowercase());
    apps
}

fn parse_desktop_entry(contents: &str) -> Option<AppEntry> {
    let mut in_entry = false;
    let mut name = None;
    let mut exec = None;
    let mut application = false;
    let mut hidden = false;
    let mut icon = None;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "Name" => name = Some(value.to_owned()),
            "Exec" => exec = Some(value),
            "Type" => application = value == "Application",
            "Icon" => icon = Some(value.to_owned()),
            "Hidden" | "NoDisplay" if value.eq_ignore_ascii_case("true") => hidden = true,
            _ => {}
        }
    }
    let command = tokenize_exec(exec?)?;
    let name = name?;
    (application && !hidden).then_some(AppEntry {
        name,
        command,
        icon,
    })
}

fn tokenize_exec(exec: &str) -> Option<Vec<String>> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for character in exec.chars() {
        if escaped {
            current.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if quote.is_none() && character.is_whitespace() {
            if !current.is_empty() {
                arguments.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if quote.is_some() || escaped {
        return None;
    }
    if !current.is_empty() {
        arguments.push(current);
    }
    arguments = arguments
        .into_iter()
        .map(|argument| strip_exec_field_codes(&argument))
        .filter(|argument| !argument.is_empty())
        .collect();
    (!arguments.is_empty()).then_some(arguments)
}

fn strip_exec_field_codes(argument: &str) -> String {
    let mut output = String::new();
    let mut characters = argument.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('%') => output.push('%'),
            Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm') => {}
            Some(other) => {
                output.push('%');
                output.push(other);
            }
            None => output.push('%'),
        }
    }
    output
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    rect_width: u32,
    rect_height: u32,
    color: u32,
) {
    for row in y..y.saturating_add(rect_height).min(height) {
        for column in x..x.saturating_add(rect_width).min(width) {
            pixels[row as usize * width as usize + column as usize] = color;
        }
    }
}

fn memfd() -> std::io::Result<std::fs::File> {
    crystal_sys::shm::memfd("crystal-shell-buffer")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_visible_desktop_entries_and_exec_quoting() {
        let app = parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=Crystal Test\nExec=/usr/bin/test-app --title 'hello world' --name=%c %% %U\nIcon=crystal-test\n",
        )
        .unwrap();
        assert_eq!(app.name, "Crystal Test");
        assert_eq!(app.icon.as_deref(), Some("crystal-test"));
        assert_eq!(
            app.command,
            [
                "/usr/bin/test-app",
                "--title",
                "hello world",
                "--name=",
                "%"
            ]
        );
        assert!(
            parse_desktop_entry(
                "[Desktop Entry]\nType=Application\nName=Hidden\nExec=hidden\nNoDisplay=true\n"
            )
            .is_none()
        );
    }

    #[test]
    fn filters_apps_case_insensitively() {
        let apps = vec![
            AppEntry {
                name: "Onyx Terminal".into(),
                command: vec!["onyx".into()],
                icon: None,
            },
            AppEntry {
                name: "Lattice Files".into(),
                command: vec!["lattice".into()],
                icon: None,
            },
        ];
        assert_eq!(matching_apps(&apps, "TER")[0].name, "Onyx Terminal");
    }

    #[test]
    fn launcher_fade_is_timed_reversible_and_premultiplied() {
        let start = std::time::Instant::now();
        let mut fade = Fade::settled(false);
        fade.set_target(true, start, true);
        assert_eq!(fade.value(start, true), 0.0);
        let middle = start + std::time::Duration::from_millis(90);
        let middle_value = fade.value(middle, true);
        assert!(middle_value > 0.5 && middle_value < 1.0);
        fade.set_target(false, middle, true);
        assert!((fade.value(middle, true) - middle_value).abs() < f32::EPSILON);
        assert!(!fade.animating(start + std::time::Duration::from_secs(1), true));

        assert_eq!(fade_argb(0x8040_2010, 128), 0x4020_1008);
        assert_eq!(fade_argb(0x8040_2010, 255), 0x8040_2010);
    }

    #[test]
    fn desktop_hit_testing_tracks_adaptive_columns() {
        let mut desktop = DesktopInteraction::default();
        desktop.ensure_layout(8, 432);
        assert_eq!(desktop.hit(30, 30), Some(0));
        assert_eq!(desktop.hit(30, 410), None);
        assert_eq!(desktop.hit(120, 30), Some(5));
        assert_eq!(desktop.hit(90, 30), None);

        desktop.lasso = Some(((20, 20), (100, 180)));
        desktop.update_lasso_selection();
        assert_eq!(desktop.selected, [0, 1, 2].into_iter().collect());
        desktop.positions[0] = (27, 31);
        align_desktop_to_grid(&mut desktop);
        assert_eq!(desktop.positions[0], (28, 32));
    }

    #[test]
    fn notification_stack_keeps_transparent_gaps() {
        let pixels = notification_pixels(
            20,
            180,
            &[
                ShellNotification {
                    id: 1,
                    summary: "One".into(),
                    body: "First".into(),
                    progress: Some(25),
                },
                ShellNotification {
                    id: 2,
                    summary: "Two".into(),
                    body: "Second".into(),
                    progress: None,
                },
            ],
        );
        assert_ne!(pixels[0], 0);
        assert_eq!(pixels[90 * 20], 0);
        assert_ne!(pixels[92 * 20], 0);
    }

    #[test]
    fn panel_status_exposes_service_failures_without_hiding_the_clock() {
        let status = PanelStatus {
            network: None,
            audio: None,
            battery: None,
            clock: "09:41".into(),
            date: "JUL 21".into(),
        };
        assert_eq!(status.label(), "NET OFF NO AUDIO NO BAT 09:41");

        let pixels = panel_pixels(
            320,
            48,
            1,
            &[],
            (0, 0),
            crystal_config::Theme::Dark,
            &status,
            None,
        );
        assert_eq!(pixels.len(), 320 * 48);
        assert!(pixels.contains(&0xff00_d4ff));
        let hovered = panel_pixels(
            320,
            48,
            1,
            &[],
            (0, 0),
            crystal_config::Theme::Dark,
            &status,
            Some(PanelHit::Launcher),
        );
        assert_ne!(pixels, hovered);
    }

    #[test]
    fn panel_audio_state_has_a_precise_interactive_region() {
        let status = PanelStatus {
            network: Some("NET".into()),
            audio: Some(pulse::SinkState {
                index: 2,
                name: "sink.test".into(),
                volumes: vec![32_768, 32_768],
                muted: true,
            }),
            battery: Some(80),
            clock: "09:41".into(),
            date: "JUL 21".into(),
        };
        assert_eq!(status.label(), "NET MUTE 50% BAT 80% 09:41");
        assert!(!audio_hit(140, 320, &status));
        assert!(audio_hit(160, 320, &status));
        assert!(!audio_hit(200, 320, &status));
    }

    #[test]
    fn panel_regions_cover_workspaces_launcher_dock_and_individual_tray_controls() {
        assert_eq!(panel_hit(16, 24, 800), Some(PanelHit::Workspace(0)));
        assert_eq!(panel_hit(52, 24, 800), Some(PanelHit::Workspace(2)));
        let dock_x = (800 - 156) / 2;
        assert_eq!(panel_hit(dock_x + 4, 24, 800), Some(PanelHit::Launcher));
        assert_eq!(panel_hit(dock_x + 44, 24, 800), Some(PanelHit::Dock(0)));
        assert_eq!(panel_hit(640, 24, 800), Some(PanelHit::Volume));
        assert_eq!(panel_hit(672, 24, 800), Some(PanelHit::Network));
        assert_eq!(panel_hit(704, 24, 800), Some(PanelHit::Battery));
        assert_eq!(panel_hit(760, 24, 800), Some(PanelHit::Clock));
    }

    #[test]
    fn local_clock_is_always_a_fixed_width_panel_value() {
        let clock = local_clock();
        assert_eq!(clock.len(), 5);
        assert_eq!(clock.as_bytes()[2], b':');
        assert!(
            clock[..2]
                .chars()
                .all(|character| character.is_ascii_digit())
        );
        assert!(
            clock[3..]
                .chars()
                .all(|character| character.is_ascii_digit())
        );
    }

    #[test]
    fn reads_connected_ssid_from_wpa_control_protocol() {
        assert_eq!(
            parse_wpa_status("bssid=00:11:22:33:44:55\nssid=Crystal Lab\nwpa_state=COMPLETED\n")
                .as_deref(),
            Some("WIFI Crystal Lab")
        );
        assert_eq!(parse_wpa_status("wpa_state=DISCONNECTED\n"), None);
    }
}
