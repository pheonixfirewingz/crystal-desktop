//! The compositor's window list, the installed apps, and their logos.

use super::*;

impl Shell {
    pub(crate) fn on_state(&mut self, body: &[u8], cx: &mut UpdateCx) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let workspace = reader.uint()?;
        let focus = (read_u64(&mut reader)?, reader.uint()?);
        let output = (reader.uint()?, reader.uint()?);
        let layout = Layout::from_wire(reader.uint()?);
        let occupancy = reader.uint()? as u16;
        let phone = PhoneMode::from_wire(reader.uint()?);
        // The window list is complete: drop icons and origins of closed windows.
        let open: std::collections::HashSet<_> = self.windows.iter().map(Window::id).collect();
        self.window_icons.retain(|id, _| open.contains(id));
        let open_pids: std::collections::HashSet<u32> = self
            .windows
            .iter()
            .map(|w| w.pid)
            .filter(|&pid| pid > 0)
            .collect();
        self.process_origins
            .retain(|pid, _| open_pids.contains(pid));
        let prev_phone = self.phone;
        let output_changed = output != self.output;
        self.workspace = workspace;
        self.focus = focus;
        self.sync_app_states();
        if self.layout != layout && phone == PhoneMode::Off {
            self.persist_layout(layout);
        }
        self.layout = layout;
        self.occupancy = occupancy;
        self.phone = phone;
        if output_changed {
            self.output = output;
            self.place_taskbar(cx);
            self.sync_status_strip(cx);
            self.sync_wallpaper(cx);
            self.close_menu(cx);
            let popover_sizes = [
                (
                    START,
                    self.start_popover.mapped,
                    self.popover_surface_width(Panel::Start),
                ),
                (
                    QUICK,
                    self.quick_popover.mapped,
                    self.popover_surface_width(Panel::Quick),
                ),
                (
                    CENTRE,
                    self.centre_popover.mapped,
                    self.popover_surface_width(Panel::Centre),
                ),
                (
                    USAGE,
                    self.usage_popover.mapped,
                    self.popover_surface_width(Panel::Usage),
                ),
                (
                    CLIPBOARD,
                    self.clipboard_popover.mapped,
                    self.popover_surface_width(Panel::Clipboard),
                ),
            ];
            for (id, mapped, width) in popover_sizes {
                if mapped {
                    cx.resize_surface(id, width, 1);
                    cx.invalidate_surface(id, Redraw::View);
                }
            }
            if self.banner_mapped {
                let width = notify::widths(self.output.0, self.compact()).0;
                cx.resize_surface(BANNER, width + SHADOW_SIDE as u32 * 2, 1);
                cx.invalidate_surface(BANNER, Redraw::View);
            }
        }
        let now = Instant::now();
        let target_dock = if phone == PhoneMode::App { 0.0 } else { 1.0 };
        if !self.phone_initialized {
            self.phone_initialized = true;
            self.dock_fade = Tween::settled(target_dock);
        } else if phone != prev_phone {
            let between_home_and_app = matches!(
                (prev_phone, phone),
                (PhoneMode::App, PhoneMode::Home) | (PhoneMode::Home, PhoneMode::App)
            );
            let duration = if between_home_and_app {
                self.motion_duration(DOCK_DURATION)
            } else {
                Duration::ZERO
            };
            self.dock_fade
                .retarget(target_dock, now, duration, RESOLVED);
        }
        if output_changed || phone != prev_phone {
            self.animate(now, cx);
        }
        if output_changed {
            if let Some(panel) = self.pending_open.take() {
                let panel = match panel.as_str() {
                    "quick-settings" => Panel::Quick,
                    "centre" => Panel::Centre,
                    "usage" => Panel::Usage,
                    "clipboard" => Panel::Clipboard,
                    _ => Panel::Start,
                };
                self.set_panel(Some(panel), cx);
            }
            if std::mem::take(&mut self.pending_desktop_menu) {
                self.open_desktop_menu(Point::new(132.0, 112.0), cx);
            }
        }
        Ok(())
    }

    /// Tells the Background portal which apps have windows and which one
    /// is focused. A Flatpak window is named by its Flatpak id, which the
    /// portal frontend matches against its running instances.
    pub(crate) fn sync_app_states(&self) {
        let Some(portal) = &self.portal else {
            return;
        };
        let states = self
            .windows
            .iter()
            .filter_map(|window| {
                let app_id = self
                    .process_origins
                    .get(&window.pid)
                    .and_then(|origin| origin.flatpak_id.clone())
                    .unwrap_or_else(|| window.app_id.clone());
                if app_id.is_empty() {
                    return None;
                }
                let active = window.id() == self.focus && !window.minimized;
                Some((app_id, if active { APP_ACTIVE } else { APP_RUNNING }))
            })
            .collect();
        portal.update_app_states(states);
    }

    pub(crate) fn on_window(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let workspace = reader.uint()?;
        let minimized = reader.uint()? != 0;
        let title = reader.string()?.chars().take(256).collect();
        let app_id: String = reader.string()?.chars().take(256).collect();
        let maximized = reader.uint()? != 0;
        let fullscreen = reader.uint()? != 0;
        let floating = reader.uint()? != 0;
        let pid = reader.uint()?;
        if !self.deterministic && pid > 0 {
            self.process_origins
                .entry(pid)
                .or_insert_with(|| crystal_sys::process::launch_origin(pid));
        }
        let window = Window {
            client,
            surface,
            workspace,
            minimized,
            title,
            app_id,
            floating,
            maximized,
            fullscreen,
            pid,
        };
        let key = taskbar::window_key_for(self, &window);
        let appdir = self
            .process_origins
            .get(&pid)
            .and_then(|origin| origin.appdir.clone());
        let app_id_hint = window.app_id.clone();
        self.crashes.note_owner(pid, &key);
        if self.windows.len() < MAX_WINDOWS {
            self.windows.push(window);
        }
        self.load_logo_for_key(&key, Some(&app_id_hint), appdir.as_deref());
        Ok(())
    }

    pub(crate) fn on_window_flags(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let flags = reader.uint()?;
        self.window_flags.insert((client, surface), flags);
        Ok(())
    }

    /// A window's own icon: its pixels, else its stock icon name resolved
    /// from the icon theme.
    pub(crate) fn on_window_icon(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let name = reader.string()?.to_owned();
        let size = reader.uint()?;
        let bytes = reader.array()?;
        let pixels: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| u32::from_ne_bytes(*pixel))
            .collect();
        let logo = if size > 0 && size <= 256 && pixels.len() == (size * size) as usize {
            Some(crystal_ui::appicon::AppLogo {
                width: size,
                height: size,
                pixels: pixels.into(),
            })
        } else if !name.is_empty() && !self.deterministic {
            crystal_ui::appicon::load(&name)
        } else {
            None
        };
        match logo {
            Some(logo) if self.window_icons.len() < MAX_WINDOW_ICONS => {
                self.window_icons.insert((client, surface), logo.clone());
                // If this window belongs to a pinned app or a program file
                // (e.g. an AppImage on the desktop) with no theme/program logo,
                // keep its window icon so it survives closing the app.
                if let Some(key) = self
                    .windows
                    .iter()
                    .find(|w| w.id() == (client, surface))
                    .map(|w| taskbar::window_key_for(self, w))
                    && !key.is_empty()
                    && !key.starts_with("crystal.")
                    && !matches!(self.logos.get(&key), Some(Some(_)))
                {
                    let is_pinned = self
                        .config
                        .current()
                        .taskbar_pins
                        .iter()
                        .any(|pin| pin == &key);
                    if is_pinned || taskbar::is_program(&key) {
                        if !self.deterministic {
                            crystal_ui::appicon::save_cached_pin_logo(&key, &logo);
                        }
                        if is_pinned {
                            self.logos.insert(key, Some(logo));
                        }
                    }
                }
            }
            _ => {
                self.window_icons.remove(&(client, surface));
            }
        }
        Ok(())
    }

    /// Loads `key`'s logo (desktop entry, program file / AppImage / mounted
    /// AppDir, Flatpak, theme icon, or persisted pin logo) unless cached or a
    /// Crystal app.
    pub(crate) fn load_logo_for_key(
        &mut self,
        key: &str,
        app_id_hint: Option<&str>,
        appdir_hint: Option<&str>,
    ) {
        // Deterministic runs (goldens) must not depend on the host's icons.
        if self.deterministic || key.is_empty() || key.starts_with("crystal.") {
            return;
        }
        if matches!(self.logos.get(key), Some(Some(_))) {
            return;
        }
        if self.logos.contains_key(key) && appdir_hint.is_none() {
            return;
        }
        if self.logos.len() >= MAX_LOGOS {
            self.trim_logos();
        }
        let mut file = None;
        let mut load = |icon: &str| {
            let (logo, from) = crystal_ui::appicon::load_with_file(icon)?;
            file = Some(from);
            Some(logo)
        };
        let logo = if taskbar::is_program(key) {
            let path = std::path::Path::new(key);
            appdir_hint
                .and_then(|dir| crystal_ui::appicon::from_appdir(std::path::Path::new(dir)))
                .or_else(|| {
                    runner::find(self.config.current(), path)
                        .and_then(|found| crystal_ui::appicon::for_program(found, path))
                })
                .or_else(|| crystal_ui::appicon::load_cached_pin_logo(key))
                .or_else(|| app_id_hint.and_then(&mut load))
        } else if let Some(fp_id) = taskbar::flatpak_id(key) {
            self.apps
                .iter()
                .find(|app| app.id.eq_ignore_ascii_case(fp_id))
                .and_then(|app| app.icon.as_deref())
                .and_then(&mut load)
                .or_else(|| load(fp_id))
                .or_else(|| crystal_ui::appicon::load_cached_pin_logo(key))
                .or_else(|| app_id_hint.and_then(&mut load))
        } else {
            self.apps
                .iter()
                .find(|app| app.id == key)
                .and_then(|app| app.icon.as_deref())
                .and_then(&mut load)
                .or_else(|| load(key))
                .or_else(|| app_id_hint.and_then(&mut load))
                .or_else(|| crystal_ui::appicon::load_cached_pin_logo(key))
        };
        if let Some(ref found) = logo
            && (taskbar::is_program(key)
                || (self
                    .config
                    .current()
                    .taskbar_pins
                    .iter()
                    .any(|pin| pin == key)
                    && (taskbar::flatpak_id(key).is_some()
                        || !self.apps.iter().any(|app| app.id == key))))
        {
            crystal_ui::appicon::save_cached_pin_logo(key, found);
        }
        match file {
            Some(file) => self.logo_files.insert(key.to_owned(), file),
            None => self.logo_files.remove(key),
        };
        self.logos.insert(key.to_owned(), logo);
    }

    /// Loads logos for all currently pinned taskbar items.
    pub(crate) fn load_pin_logos(&mut self) {
        let pins = self.config.current().taskbar_pins.clone();
        for pin in pins {
            self.load_logo_for_key(&pin, None, None);
        }
    }

    /// The taskbar keys of apps with open windows.
    pub(crate) fn window_app_keys(&self) -> Vec<String> {
        self.windows
            .iter()
            .map(|w| taskbar::window_key_for(self, w))
            .collect()
    }

    /// Drops every logo but those of pinned apps, open windows, and the
    /// apps Start shows now.
    pub(crate) fn trim_logos(&mut self) {
        let mut keep = self.window_app_keys();
        keep.extend(self.config.current().taskbar_pins.iter().cloned());
        if self.panel() == Some(Panel::Start) {
            keep.extend(self.start_logo_keys());
        }
        self.logos.retain(|key, _| keep.contains(key));
        self.logo_files.retain(|key, _| keep.contains(key));
    }

    /// Runnable Start items for the current query/view and taskbar pins.
    pub fn start_items(&self) -> Vec<start::Item> {
        self.start.items_with_pins(
            &self.apps,
            &self.config.current().taskbar_pins,
            self.compact(),
        )
    }

    /// Keys of the apps in Start's first [`MAX_START_LOGOS`] items.
    pub(crate) fn start_logo_keys(&self) -> Vec<String> {
        self.start_items()
            .into_iter()
            .filter_map(|item| match item {
                start::Item::App(index) => self.apps.get(index).map(|app| app.id.clone()),
                start::Item::Pinned(key) => Some(key),
                _ => None,
            })
            .take(MAX_START_LOGOS)
            .collect()
    }

    /// Reloads discovered `.desktop` entries (including Flatpak exports) when
    /// an application directory changes on disk.
    pub(crate) fn refresh_apps(&mut self, cx: &mut UpdateCx) {
        if self.deterministic {
            return;
        }
        let fresh = apps::discover();
        self.apps_omitted = fresh.omitted;
        self.apply_apps(fresh.apps, cx);
    }

    /// Installs the app list `fresh` and reloads the logos that went stale: a
    /// new `Icon=`, a replaced icon file (an upgrade), or an icon that was
    /// missing before (installed after its `.desktop` file).
    pub(crate) fn apply_apps(&mut self, fresh: Vec<AppEntry>, cx: &mut UpdateCx) {
        fn icons(apps: &[AppEntry]) -> HashMap<&str, Option<&str>> {
            apps.iter()
                .map(|app| (app.id.as_str(), app.icon.as_deref()))
                .collect()
        }
        let (old_icons, new_icons) = (icons(&self.apps), icons(&fresh));
        let kept = self.logos.len();
        self.logos.retain(|key, logo| {
            let file = self.logo_files.get(key);
            logo.is_some()
                && match (old_icons.get(key.as_str()), new_icons.get(key.as_str())) {
                    // Without an icon file this was a stand-in (a window's
                    // own icon or a saved logo): look for the real one.
                    (Some(old), Some(new)) => old == new && file.is_some_and(IconFile::is_current),
                    (None, None) => file.is_none_or(IconFile::is_current),
                    _ => false,
                }
        });
        if fresh == self.apps && self.logos.len() == kept {
            return;
        }
        self.logo_files
            .retain(|key, _| self.logos.contains_key(key));
        self.apps = fresh;
        self.load_pin_logos();
        let window_keys: Vec<(String, String)> = self
            .windows
            .iter()
            .map(|w| (taskbar::window_key_for(self, w), w.app_id.clone()))
            .collect();
        for (key, app_id) in window_keys {
            self.load_logo_for_key(&key, Some(&app_id), None);
        }
        if self.panel() == Some(Panel::Start) {
            self.load_start_logos();
            cx.invalidate_surface(START, Redraw::View);
        }
        cx.invalidate_surface(TASKBAR, Redraw::View);
    }

    /// Loads logos for the apps Start currently displays (on open, All apps
    /// toggle, and search edits).
    pub(crate) fn load_start_logos(&mut self) {
        for key in self.start_logo_keys() {
            self.load_logo_for_key(&key, None, None);
        }
    }

    pub(crate) fn on_window_menu(&mut self, body: &[u8], cx: &mut UpdateCx) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let point = Point::new(reader.int()? as f32, reader.int()? as f32);
        if let Some(window) = self
            .windows
            .iter()
            .find(|window| window.id() == (client, surface))
        {
            self.open_menu(menu::window(self, window), MenuAnchor::Point(point), cx);
        }
        Ok(())
    }
}
