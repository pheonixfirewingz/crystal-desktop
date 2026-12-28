//! What each message does, by area. [`App::update`](crystal_ui::App)
//! routes every message to one of these.
use super::*;

impl Refract {
    /// Moves between pages, searches, and pages through long lists.
    pub(super) fn on_navigation(&mut self, msg: Msg) -> Redraw {
        match msg {
            Msg::Go(page) => {
                self.go(page);
                self.sync_page(self.compact);
            }
            Msg::History(step) => {
                let next = self
                    .index
                    .saturating_add_signed(step)
                    .min(self.history.len() - 1);
                if next != self.index {
                    self.index = next;
                    self.reset_page();
                    self.start_page_motion(1.0, PAGE_DURATION);
                    self.sync_page(self.compact);
                }
            }
            Msg::PhoneBack => {
                self.phone_stack.pop();
                self.reset_page();
                self.start_page_motion(-1.0, PHONE_PUSH_DURATION);
                self.sync_page(self.compact);
            }
            Msg::Search => {
                self.searching = true;
                self.installed_searching = false;
            }
            Msg::SearchInstalled => {
                self.installed_searching = true;
                self.searching = false;
            }
            Msg::Select(key) => {
                self.selected_rule_span = None;
                self.selected = (self.selected != Some(key)).then_some(key);
                if self.selected.is_some() {
                    let now = Instant::now();
                    self.anim_now = now;
                    self.dropdown_motion =
                        Tween::start(0.0, 1.0, now, DROPDOWN_DURATION, self.motion_policy());
                }
            }
            Msg::AppPage(page) => self.app_page = page,
            Msg::Scroll(offset) => {
                self.offset = offset;
                return Redraw::None;
            }
            Msg::Info(info) => self.status = Some(info.into()),
            Msg::UpdatesPage(page) => self.updates_page = page,
            Msg::InstalledPage(page) => self.installed_page = page,
            Msg::InstalledFilter(filter) => {
                self.installed_filter = filter;
                self.installed_page = 0;
            }
            // `update` routes every other message elsewhere.
            _ => {}
        }
        Redraw::View
    }

    /// Wallpapers, their schedule, window rules, and shortcuts.
    pub(super) fn on_personalise(&mut self, msg: Msg) -> Redraw {
        match msg {
            Msg::WallpaperFile => self.open_chooser(ChooserTarget::DefaultWallpaper, None),
            Msg::AddSchedulePreset(when) => {
                self.selected = None;
                self.selected_rule_span = None;
                let name = when.default_name();
                self.open_chooser(ChooserTarget::NewRule { name, when }, None);
            }
            Msg::AddDateRule => {
                self.selected = None;
                self.selected_rule_span = None;
                self.open_dialog(
                    Dialog::AddDateRule { error: None },
                    Some(TextField::new(String::new())),
                );
            }
            Msg::AddTimeRule => {
                self.selected = None;
                self.selected_rule_span = None;
                self.open_dialog(
                    Dialog::AddTimeRule { error: None },
                    Some(TextField::new(String::new())),
                );
            }
            Msg::AddWindowRule => {
                self.selected = None;
                self.open_window_rule_form(None, Default::default());
            }
            Msg::RemoveWindowRule(index) => {
                let _ = self.store.reload();
                let mut c = self.store.current().clone();
                if index < c.window_rules.len() {
                    c.window_rules.remove(index);
                    self.status = self.store.save(c).err().map(|e| e.to_string());
                }
            }
            Msg::EditShortcut(action) => {
                self.selected = None;
                let current =
                    crystal_config::effective_shortcut(&self.store.current().shortcuts, action)
                        .map_or_else(|| "off".into(), |combo| combo.to_string());
                self.open_dialog(
                    Dialog::EditShortcut {
                        action,
                        conflict_combo: None,
                        conflict_names: None,
                        error: None,
                    },
                    Some(TextField::new(current)),
                );
            }
            Msg::ResetAllShortcuts => {
                let _ = self.store.reload();
                let mut c = self.store.current().clone();
                if !c.shortcuts.is_empty() {
                    c.shortcuts.clear();
                    self.status = self.store.save(c).err().map(|e| e.to_string());
                }
            }
            Msg::RuleWallpaper(index) => {
                self.selected_rule_span = None;
                let current = self
                    .store
                    .current()
                    .wallpaper_schedule
                    .rules
                    .get(index)
                    .map(|rule| rule.wallpaper.clone());
                self.open_chooser(ChooserTarget::ScheduleRule(index), current.as_deref());
            }
            Msg::SelectRuleSpan(index) => {
                self.selected = None;
                self.selected_rule_span = (self.selected_rule_span != Some(index)).then_some(index);
                if self.selected_rule_span.is_some() {
                    let now = Instant::now();
                    self.anim_now = now;
                    self.dropdown_motion =
                        Tween::start(0.0, 1.0, now, DROPDOWN_DURATION, self.motion_policy());
                }
            }
            Msg::SetRuleSpan(index, span) => {
                self.selected_rule_span = None;
                self.mutate_config(|c| {
                    if let Some(rule) = c.wallpaper_schedule.rules.get_mut(index)
                        && let crystal_config::WallpaperWindow::Holiday { span: current, .. } =
                            &mut rule.when
                    {
                        *current = span;
                    }
                });
                self.sync_page(self.compact);
            }
            Msg::ToggleRule(index) => {
                let mut next_on = None;
                self.mutate_config(|c| {
                    if let Some(rule) = c.wallpaper_schedule.rules.get_mut(index) {
                        rule.enabled = !rule.enabled;
                        next_on = Some(rule.enabled);
                    }
                });
                if let Some(on) = next_on {
                    self.animate_switch(&format!("rule:{index}"), on);
                }
                self.sync_page(self.compact);
            }
            Msg::RemoveRule(index) => {
                self.selected_rule_span = None;
                self.mutate_config(|c| {
                    if index < c.wallpaper_schedule.rules.len() {
                        c.wallpaper_schedule.rules.remove(index);
                    }
                });
                self.sync_page(self.compact);
            }
            Msg::AutoMatchWallpapers => {
                self.auto_match_wallpapers();
                self.sync_page(self.compact);
            }
            Msg::Chooser(msg) => {
                let Some(chooser) = &mut self.chooser else {
                    return Redraw::None;
                };
                let event = chooser.update(msg);
                return self.chooser_event(event);
            }
            // `update` routes every other message elsewhere.
            _ => {}
        }
        Redraw::View
    }

    /// Sliders, switches, dropdowns, and default apps.
    pub(super) fn on_setting(&mut self, msg: Msg) -> Redraw {
        match msg {
            Msg::Slide(key, value) => {
                if self.slider == Some((key, value)) {
                    return Redraw::None;
                }
                self.slider = Some((key, value));
                // Volume follows the slider like Quick Settings does.
                if let Err(error) = self.hardware.preview_level(key, value) {
                    self.status = Some(error.to_string());
                }
                return Redraw::View;
            }
            Msg::CommitSlider => {
                if let Some((key, value)) = self.slider.take() {
                    if crate::hardware::Hardware::is_sound_key(key) {
                        self.status = self
                            .hardware
                            .set_sound(key, &value.to_string())
                            .err()
                            .map(|e| e.to_string());
                    } else {
                        self.save(key, value.to_string());
                    }
                }
            }
            Msg::Allow(id, on) => {
                let switch_key = format!("allow:{id}");
                self.animate_switch(&switch_key, on);
                self.save(&switch_key, if on { "on" } else { "off" }.into());
            }
            Msg::Set(key, value) => {
                self.selected = None;
                if value == "on" || value == "off" {
                    let on = value == "on";
                    self.animate_switch(key, on);
                    if key == "glass" {
                        self.animate_switch("reduce_glass", !on);
                    } else if key == "motion" {
                        self.animate_switch("reduce_motion", !on);
                    }
                }
                // Settings the system keeps itself are not written to config.
                let result = match key {
                    "output_device" => Some(self.hardware.set_output_device(&value)),
                    "input_device" => Some(self.hardware.set_input_device(&value)),
                    "timezone" => Some(self.hardware.set_timezone(&value)),
                    "auto_time" => Some(self.hardware.set_ntp(value == "on")),
                    key if crate::hardware::Hardware::is_sound_key(key) => {
                        Some(self.hardware.set_sound(key, &value))
                    }
                    _ => None,
                };
                // Without Location services Crystal forgets where it was;
                // Night Light falls back to the time zone's coordinates.
                if key == "location" && value == "off" {
                    self.save("night_light_location", String::new());
                }
                if key == "default_files" && !value.is_empty() && !self.hardware.is_deterministic()
                {
                    let desktop_id = if value.ends_with(".desktop") {
                        value.clone()
                    } else {
                        format!("{value}.desktop")
                    };
                    let _ = crate::defaults::write_default(&desktop_id, &["inode/directory"]);
                }
                match result {
                    Some(result) => self.status = result.err().map(|e| e.to_string()),
                    None => self.save(key, value),
                }
                if matches!(key, "wallpaper" | "wallpaper_schedule") {
                    self.sync_page(self.compact);
                }
            }
            Msg::SetDefaultApp(role, app) => {
                self.selected = None;
                if let Some(defaults) = &mut self.hardware.defaults {
                    defaults.set(role, &app);
                }
            }
            Msg::InstallApp(role) => {
                if let Some(defaults) = &mut self.hardware.defaults {
                    defaults.install(role);
                }
            }
            // `update` routes every other message elsewhere.
            _ => {}
        }
        Redraw::View
    }

    /// Wi-Fi, VPN, hotspot, proxy, and Bluetooth.
    pub(super) fn on_connection(&mut self, msg: Msg) -> Redraw {
        match msg {
            Msg::OtherNetwork => self.open_hidden_network(Security::Psk, None, String::new()),
            Msg::Join(ssid) => self.join(ssid, Secret::None, false, None),
            Msg::Disconnect => {
                self.status = self.hardware.disconnect_wifi().err().map(|e| e.to_string())
            }
            Msg::Forget(ssid) => self.open_dialog(Dialog::Forget(ssid), None),
            Msg::Vpn(path, on) => {
                self.status = self
                    .hardware
                    .set_vpn(&path, on)
                    .err()
                    .map(|e| e.to_string());
                if self.status.is_none() {
                    self.animate_switch(&format!("vpn:{path}"), on);
                }
                // Quick Settings switches the VPN used last.
                let id = self
                    .hardware
                    .wifi
                    .as_ref()
                    .and_then(|nm| nm.vpns().iter().find(|vpn| vpn.path == path))
                    .map(|vpn| vpn.id.clone());
                if on
                    && let Some(id) = id
                    && self.store.current().preference("vpn", "") != id
                {
                    self.save("vpn", id);
                }
            }
            Msg::RemoveVpn(path) => {
                let id = self
                    .hardware
                    .wifi
                    .as_ref()
                    .and_then(|nm| nm.vpns().iter().find(|vpn| vpn.path == path))
                    .map_or_else(|| "this VPN".to_owned(), |vpn| vpn.id.clone());
                self.open_dialog(Dialog::RemoveVpn { path, id }, None);
            }
            Msg::AddVpn => self.open_chooser(ChooserTarget::Vpn, None),
            Msg::Hotspot(on) => {
                self.status = self.hardware.set_hotspot(on).err().map(|e| e.to_string());
                if self.status.is_none() {
                    self.animate_switch("hotspot", on);
                }
            }
            Msg::EditHotspot => self.open_hotspot(None, None),
            Msg::EditProxy(key) => self.open_proxy(key, None, None),
            Msg::BluetoothDevice(path) => {
                self.status = self
                    .hardware
                    .bluetooth_device(&path, crate::hardware::DeviceAction::Toggle)
                    .err()
                    .map(|e| e.to_string());
            }
            Msg::RemoveDevice(path) => self.open_dialog(Dialog::RemoveDevice(path), None),
            // `update` routes every other message elsewhere.
            _ => {}
        }
        Redraw::View
    }

    /// The open dialog and its form.
    pub(super) fn on_dialog(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Confirm => self.confirm_dialog(),
            Msg::Cancel => self.close_dialog(),
            Msg::FormPointer(index, event) => {
                if index != self.form_focus {
                    self.focus_form(index);
                }
                let Some((_, field)) = self.form.get(index) else {
                    return Redraw::None;
                };
                field.pointer(event, cx.modifiers().shift);
                return Redraw::View;
            }
            Msg::Field(event) => {
                let Some(field) = &self.field else {
                    return Redraw::None;
                };
                return field.pointer(event, cx.modifiers().shift);
            }
            Msg::FieldFocus => return Redraw::None,
            Msg::FormChoice(index) => match &mut self.dialog {
                Some(Dialog::HiddenNetwork { security, .. }) => {
                    if let Some((option, _)) = HIDDEN_SECURITY.get(index) {
                        *security = *option;
                    }
                }
                Some(Dialog::WifiSignIn { method, .. }) => {
                    if let Some(option) = EapMethod::ALL.get(index) {
                        *method = *option;
                    }
                }
                _ => {}
            },
            Msg::FormSwitch => {
                if let Some(Dialog::AddUser { admin, .. }) = &mut self.dialog {
                    *admin = !*admin;
                    let on = *admin;
                    self.animate_switch("form_admin", on);
                }
                if let Some(Dialog::WifiSignIn { unchecked, .. }) = &mut self.dialog {
                    *unchecked = !*unchecked;
                    let on = *unchecked;
                    self.animate_switch("form_unchecked", on);
                }
            }
            // `update` routes every other message elsewhere.
            _ => {}
        }
        Redraw::View
    }

    /// Sound and notification tests, storage, updates, firmware, printers,
    /// power, and About.
    pub(super) fn on_system(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::TestMicrophone => {
                self.status = self.hardware.toggle_meter().err().map(|e| e.to_string());
            }
            Msg::TestNotification => {
                self.status = crystal_ui::dbus::send_test_notification()
                    .err()
                    .map(|e| e.to_string());
            }
            Msg::EmptyTrash => {
                if let Some(trash) = self
                    .hardware
                    .storage
                    .as_ref()
                    .and_then(|s| s.breakdown.as_ref())
                    .map(|b| b.trash)
                    .filter(|t| t.items > 0)
                {
                    self.open_dialog(
                        Dialog::EmptyTrash {
                            items: trash.items,
                            bytes: trash.bytes,
                        },
                        None,
                    );
                }
            }
            Msg::CleanTemp => {
                if let Some(bytes) = self
                    .hardware
                    .storage
                    .as_ref()
                    .and_then(|s| s.breakdown.as_ref())
                    .map(|b| b.temp_bytes)
                    .filter(|&bytes| bytes > 0)
                {
                    self.open_dialog(Dialog::CleanTemp { bytes }, None);
                }
            }
            Msg::RefreshStorage => {
                if let Some(storage) = &mut self.hardware.storage {
                    storage.refresh();
                }
            }
            Msg::CheckUpdates => {
                if let Some(updates) = &mut self.hardware.updates {
                    self.status = None;
                    updates.check();
                }
                if let Some(firmware) = &mut self.hardware.firmware {
                    firmware.load(true);
                }
            }
            Msg::AllowThunderbolt(uid) => {
                if let Some(thunderbolt) = &mut self.hardware.thunderbolt {
                    thunderbolt.start(crate::thunderbolt::Job::Allow(uid));
                }
            }
            Msg::ForgetThunderbolt(uid) => {
                if let Some(thunderbolt) = &mut self.hardware.thunderbolt {
                    thunderbolt.start(crate::thunderbolt::Job::Forget(uid));
                }
            }
            Msg::UpdateFirmware(device) => {
                if let Some(firmware) = &mut self.hardware.firmware {
                    self.status = None;
                    firmware.install(device);
                }
            }
            Msg::RunUpdates => {
                if let Some((count, image)) = self
                    .hardware
                    .updates
                    .as_ref()
                    .filter(|u| {
                        !u.busy() && (!u.snapshot.pending.is_empty() || u.snapshot.system_unlisted)
                    })
                    .map(|u| {
                        (
                            u.snapshot.pending.len(),
                            u.snapshot.manager.is_some_and(PackageManager::is_image),
                        )
                    })
                {
                    self.open_dialog(Dialog::RunUpdates { count, image }, None);
                }
            }
            Msg::RestartForUpdate => {
                if self.hardware.updates.as_ref().is_some_and(|u| !u.busy()) {
                    self.open_dialog(Dialog::RestartForUpdate, None);
                }
            }
            Msg::OpenEngineSettings(program) => {
                self.reap_engine_windows();
                if self.engine_windows.len() >= MAX_ENGINE_WINDOWS {
                    self.status = Some("Close an open settings window first".into());
                    return Redraw::View;
                }
                let mut command = std::process::Command::new(program);
                match crystal_sys::process::spawn(&mut command) {
                    Ok(child) => {
                        let exited = crystal_sys::process::exit_notifier(&child).ok();
                        self.engine_windows.push((child, exited));
                    }
                    Err(error) => self.status = Some(format!("Could not open {program}: {error}")),
                }
            }
            Msg::RunUpdatesTerminal => {
                if let Some(updates) = &mut self.hardware.updates
                    && !updates.busy()
                {
                    self.status = None;
                    updates.run_updates_in_terminal();
                }
            }
            Msg::UninstallPackage {
                name,
                id,
                source,
                scope,
            } => {
                if self.hardware.updates.as_ref().is_some_and(|u| !u.busy()) {
                    self.open_dialog(
                        Dialog::UninstallPackage {
                            name,
                            id,
                            source,
                            scope,
                        },
                        None,
                    );
                }
            }
            Msg::UpdateFlatpak { name, id, scope } => {
                if let Some(updates) = &mut self.hardware.updates
                    && !updates.busy()
                {
                    self.status = None;
                    updates.update_flatpak(name, id, scope);
                }
            }
            Msg::Printing(action) => self.start_printing(action),
            Msg::Power(job) => self.start_power(job),
            Msg::AddPrinter => {
                self.open_add_printer(None);
                if let Some(printing) = &mut self.hardware.printing {
                    printing.start(crate::printing::Action::FindDevices);
                }
            }
            Msg::RefreshPrinters => {
                if let Some(printing) = &mut self.hardware.printing {
                    printing.reload();
                }
            }
            Msg::CopySystemInfo => {
                if let Some(info) = &self.hardware.about {
                    let renderer = self.store.current().preference("renderer", "Automatic");
                    let report = info.to_report(
                        env!("CARGO_PKG_VERSION"),
                        renderer,
                        &self.hardware.display(),
                    );
                    cx.set_clipboard(report);
                    self.hardware.about_copied = true;
                }
            }
            Msg::RefreshAbout => {
                self.hardware.refresh_about();
            }
            // `update` routes every other message elsewhere.
            _ => {}
        }
        Redraw::View
    }

    /// Passwords, permissions, fingerprints, and accounts.
    pub(super) fn on_accounts(&mut self, msg: Msg) -> Redraw {
        match msg {
            Msg::ChangeOwnPassword => self.open_own_password(None),
            Msg::ChangeDiskPassword => self.open_disk_password(None),
            Msg::SetPermission(record, allowed) => {
                let key = format!("perm:{}:{}", record.resource.label(), record.app);
                self.animate_switch(&key, allowed);
                if let Some(privacy) = &mut self.hardware.privacy {
                    privacy.start(crate::privacy::Job::Set(record, allowed));
                }
            }
            Msg::ForgetPermission(record) => {
                if let Some(privacy) = &mut self.hardware.privacy {
                    privacy.start(crate::privacy::Job::Forget(record));
                }
            }
            Msg::ChangeAvatar => self.open_chooser(ChooserTarget::Avatar, None),
            Msg::EnrollFinger => {
                if let Some(fingerprint) = &mut self.hardware.fingerprint {
                    fingerprint.enroll();
                }
            }
            Msg::CancelEnroll => {
                if let Some(fingerprint) = &mut self.hardware.fingerprint {
                    fingerprint.cancel();
                }
            }
            Msg::RemoveFingerprints => {
                if let Some(fingerprint) = &mut self.hardware.fingerprint {
                    fingerprint.remove_all();
                }
            }
            Msg::SetUserPassword(user) => self.open_set_password(user, None),
            Msg::AddUser => self.open_add_user(false, None, Default::default()),
            Msg::RemoveUser(user) => self.open_dialog(Dialog::RemoveUser(user), None),
            Msg::SetAutoLogin(on) => {
                self.animate_switch("auto_login", on);
                let user = on.then(|| {
                    self.hardware
                        .accounts
                        .as_ref()
                        .and_then(|a| a.snapshot.as_ref())
                        .and_then(|s| s.current())
                        .map_or_else(|| self.name.clone(), |me| me.user.clone())
                });
                self.start_account_job(crate::accounts::Job::AutoLogin(user));
            }
            Msg::SetUserAdmin(user, admin) => {
                self.start_account_job(crate::accounts::Job::SetAdmin { user, admin });
            }
            // `update` routes every other message elsewhere.
            _ => {}
        }
        Redraw::View
    }
}
