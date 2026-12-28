//! Notifications in the shell: incoming events, the notices the shell posts
//! itself (alarm, location, Thunderbolt, crashes, configuration errors),
//! actions, replies, and opening the app behind one.

use super::*;

impl Shell {
    /// Applies a batch of D-Bus events: every new notification joins the
    /// list, and only the newest becomes the banner.
    pub(crate) fn apply_notification_events(
        &mut self,
        events: impl IntoIterator<Item = crystal_ui::dbus::NotificationEvent>,
        cx: &mut UpdateCx,
    ) {
        let now = Instant::now();
        let mut newest = None;
        let mut changed = false;
        for event in events {
            match event {
                crystal_ui::dbus::NotificationEvent::Show(mut incoming) => {
                    let rich = notify::Rich::from_bus(&mut incoming);
                    let crystal_ui::dbus::IncomingNotification {
                        id,
                        app,
                        desktop_entry,
                        summary,
                        body,
                        ..
                    } = *incoming;
                    // The `desktop-entry` hint names the app better than
                    // `app_name` does.
                    let (app, app_name) = match notify::resolve_app(&self.apps, &desktop_entry) {
                        (key, name) if !desktop_entry.is_empty() && key != "system" => {
                            (key, if app.trim().is_empty() { name } else { app })
                        }
                        _ => notify::resolve_app(&self.apps, &app),
                    };
                    if !self.config.current().notifications.allowed(&app) {
                        continue;
                    }
                    let urgency = rich.urgency;
                    let notification = Notification {
                        rich,
                        id,
                        app,
                        app_name,
                        summary,
                        body,
                        at: now,
                    };
                    let unread = self.panel() != Some(Panel::Centre);
                    // Low urgency goes to the centre quietly.
                    if self.notifications.push(notification, unread)
                        && urgency != crystal_ui::dbus::Urgency::Low
                    {
                        newest = Some(id);
                    }
                    changed = true;
                }
                crystal_ui::dbus::NotificationEvent::Close { id } => {
                    changed |= self.notifications.remove(id).is_some();
                }
            }
        }
        if !changed {
            return;
        }
        self.after_list_change(cx);
        if let Some(id) = newest
            && self.panel() != Some(Panel::Centre)
            && (!self.quick().do_not_disturb || self.is_critical(id))
        {
            self.show_banner(id, cx);
        }
    }

    /// Rings the alarm once on its minute.
    pub(crate) fn check_alarm(&mut self, cx: &mut UpdateCx) {
        let config = self.config.current();
        if config.preference("alarm", "off") != "on" {
            return;
        }
        let Some((hour, minute)) = calendar::parse_alarm(config.preference("alarm_time", ""))
        else {
            return;
        };
        let Some(now) = crystal_sys::time::local_time() else {
            return;
        };
        let day = calendar::days_from_civil(now.year, now.month, now.day);
        if (now.hour, now.minute) != (hour, minute) || self.alarm_rang == Some(day) {
            return;
        }
        self.alarm_rang = Some(day);
        let h24 = config.preference("clock_24h", "on") == "on";
        let time = calendar::clock_text(i64::from(hour * 3600 + minute * 60), 0, h24);
        self.ring(notify::ALARM, "Alarm".into(), format!("It is {time}."), cx);
    }

    /// A timer or alarm notification: critical, so it shows through Do not
    /// disturb and stays until dismissed, with the alert sound.
    pub(crate) fn ring(&mut self, id: u32, summary: String, body: String, cx: &mut UpdateCx) {
        self.notifications.remove(id);
        self.post(
            Notification {
                rich: notify::Rich {
                    urgency: crystal_ui::dbus::Urgency::Critical,
                    ..notify::Rich::default()
                },
                id,
                app: "system".into(),
                app_name: "Clock".into(),
                summary,
                body,
                at: Instant::now(),
            },
            cx,
        );
    }

    pub(crate) fn is_critical(&self, id: u32) -> bool {
        self.notifications
            .get(id)
            .is_some_and(|notification| notification.rich.critical())
    }

    /// Tells a notification's sender what the user did with it.
    pub(crate) fn answer(
        &self,
        notification: &Notification,
        reply: crystal_ui::dbus::NotificationReply,
    ) {
        match &notification.rich.origin {
            notify::Origin::Bus => {
                if let Some(outbox) = &self.notification_outbox {
                    outbox.send(reply);
                }
            }
            notify::Origin::Portal { app_id, id } => {
                if let (crystal_ui::dbus::NotificationReply::Action { key, .. }, Some(portal)) =
                    (reply, &self.portal)
                {
                    portal.notification_action(app_id.clone(), id.clone(), key);
                }
            }
            notify::Origin::Shell | notify::Origin::Restored => {}
        }
    }

    /// Removes notifications the user dismissed, telling their senders.
    pub(crate) fn dismiss(&mut self, ids: Vec<u32>, cx: &mut UpdateCx) {
        for id in ids {
            if let Some(notification) = self.notifications.remove(id) {
                self.answer(
                    &notification,
                    crystal_ui::dbus::NotificationReply::Closed {
                        id,
                        reason: CLOSED_DISMISSED,
                    },
                );
            }
        }
        self.after_list_change(cx);
    }

    /// Runs a notification's action: the sender hears it, and the
    /// notification goes unless it is resident.
    pub(crate) fn invoke_action(&mut self, id: u32, key: String, cx: &mut UpdateCx) {
        let Some(notification) = self.notifications.get(id).cloned() else {
            return;
        };
        self.answer(
            &notification,
            crystal_ui::dbus::NotificationReply::Action { id, key },
        );
        if !notification.rich.resident {
            self.dismiss(vec![id], cx);
        }
        self.close_all(cx);
    }

    /// Sends the typed inline reply and ends replying.
    pub(crate) fn send_reply(&mut self, cx: &mut UpdateCx) {
        let Some((id, text)) = self.notifications.replying.take() else {
            return;
        };
        let text = text.trim().to_owned();
        if let Some(notification) = self.notifications.get(id).cloned()
            && !text.is_empty()
        {
            self.answer(
                &notification,
                crystal_ui::dbus::NotificationReply::Replied { id, text },
            );
            if !notification.rich.resident {
                self.dismiss(vec![id], cx);
                return;
            }
        }
        self.after_list_change(cx);
    }

    /// Keys while an inline reply is typed in the centre.
    pub(crate) fn on_reply_key(&mut self, key: &KeyEvent, cx: &mut UpdateCx) {
        let Some((_, text)) = self.notifications.replying.as_mut() else {
            return;
        };
        match key.key {
            Key::Escape => {
                self.notifications.replying = None;
                self.sync_panel(cx, false);
            }
            Key::Enter => {
                self.send_reply(cx);
                return;
            }
            Key::Backspace => {
                text.pop();
            }
            Key::Raw(KEY_V) if key.modifiers.ctrl => {
                cx.request_clipboard();
                return;
            }
            _ => {
                if let Some(ch) = key.text
                    && !ch.is_control()
                    && text.chars().count() < notify::MAX_REPLY
                {
                    text.push(ch);
                }
            }
        }
        cx.invalidate_surface(CENTRE, Redraw::View);
    }

    /// Stores where the computer is for Night Light's sunset schedule and,
    /// when asked, moves the system to the nearest time zone.
    pub(crate) fn apply_location(&mut self, latitude: f64, longitude: f64) {
        let current = self.config.current();
        if current.preference("location", "off") != "on" {
            return;
        }
        let place = location::rounded(latitude, longitude);
        if current.preference("night_light_location", "") != place {
            let mut config = current.clone();
            config
                .preferences
                .insert("night_light_location".into(), place);
            if let Err(error) = self.config.save(config) {
                eprintln!("crystal-shell: cannot save the location: {error}");
            }
        }
        if self.config.current().preference("auto_timezone", "off") == "on"
            && let Some(zone) = crystal_config::zone_table()
                .and_then(|table| crystal_config::nearest_zone(&table, latitude, longitude))
            && crystal_config::timezone_name().as_deref() != Some(zone.as_str())
        {
            location::set_timezone(zone);
        }
    }

    /// An app asked for the location for the first time and was refused;
    /// clicking the notification opens Privacy & Security, where it is
    /// listed with a switch.
    pub(crate) fn post_location_asked(&mut self, cx: &mut UpdateCx) {
        let asked = self
            .radios
            .as_mut()
            .map(|radios| std::mem::take(&mut radios.geo_agent.asked))
            .unwrap_or_default();
        let Some(app) = asked.last() else {
            return;
        };
        let (_, name) = notify::resolve_app(&self.apps, app);
        self.notifications.remove(notify::LOCATION_ASKED);
        self.post(
            Notification {
                rich: notify::Rich::default(),
                id: notify::LOCATION_ASKED,
                app: "crystal.refract".into(),
                app_name: "Settings".into(),
                summary: "Location request blocked".into(),
                body: format!(
                    "{name} asked where this computer is. Allow it in Privacy & Security."
                ),
                at: Instant::now(),
            },
            cx,
        );
    }

    /// Tells the user about Thunderbolt devices that wait for approval;
    /// clicking the notification opens Privacy & Security.
    pub(crate) fn post_thunderbolt(&mut self, cx: &mut UpdateCx) {
        let waiting = self
            .radios
            .as_mut()
            .map(|radios| std::mem::take(&mut radios.thunderbolt_waiting))
            .unwrap_or_default();
        let Some(name) = waiting.last() else {
            return;
        };
        let name = if name.is_empty() { "A device" } else { name };
        self.notifications.remove(notify::THUNDERBOLT);
        self.post(
            Notification {
                rich: notify::Rich::default(),
                id: notify::THUNDERBOLT,
                app: "crystal.refract".into(),
                app_name: "Settings".into(),
                summary: "Thunderbolt device waiting".into(),
                body: format!("{name} cannot be used until you allow it in Privacy & Security."),
                at: Instant::now(),
            },
            cx,
        );
    }

    /// Tells the user which apps quit unexpectedly, one notification per
    /// app, and collects reports for Crystal's own processes. Crashes of
    /// helpers without a window (renderers, tools) stay quiet.
    pub(crate) fn on_crashes(
        &mut self,
        crashes: Vec<crystal_sys::crash::Crash>,
        cx: &mut UpdateCx,
    ) {
        let now = Instant::now();
        for crash in crashes {
            let crystal = crash::is_crystal(&crash);
            let key = self
                .crashes
                .owner(crash.pid)
                .map(str::to_owned)
                .or_else(|| {
                    self.windows
                        .iter()
                        .find(|window| window.pid == crash.pid)
                        .map(|window| taskbar::window_key_for(self, window))
                })
                .or_else(|| {
                    crystal
                        .then(|| {
                            self.apps
                                .iter()
                                .find(|app| crash::runs(app, &crash.command))
                        })
                        .flatten()
                        .map(|app| app.id.clone())
                });
            let (key, name, body) = match key {
                Some(key) => {
                    let name = taskbar::display_name(self, &key).to_owned();
                    let body = if crystal {
                        "Click to open it again. A crash report was saved."
                    } else {
                        "Click to open it again."
                    };
                    (key, name, body)
                }
                None if crystal => {
                    let name = crash::component_name(&crash.command).unwrap_or(&crash.command);
                    let body = "A crash report was saved. Click to see it.";
                    ("system".to_owned(), name.to_owned(), body)
                }
                None => continue,
            };
            if crystal {
                self.crashes.collect(crash, now);
            }
            let id = notify::crash_id(&self.notifications, &key);
            self.notifications.remove(id);
            let summary = format!("{name} quit unexpectedly");
            let app_name = if key == "system" {
                "Crystal".to_owned()
            } else {
                name
            };
            self.post(
                Notification {
                    rich: notify::Rich::default(),
                    id,
                    app: key,
                    app_name,
                    summary,
                    body: body.to_owned(),
                    at: now,
                },
                cx,
            );
        }
    }

    /// Posts one notification from the shell itself.
    pub(crate) fn post(&mut self, notification: Notification, cx: &mut UpdateCx) {
        let id = notification.id;
        let centre = self.panel() == Some(Panel::Centre);
        self.notifications.push(notification, !centre);
        self.after_list_change(cx);
        if !centre && (!self.quick().do_not_disturb || self.is_critical(id)) {
            self.show_banner(id, cx);
        }
    }

    /// Redraws what shows the list: the badge, the centre while open, and
    /// the banner (which leaves when its notification is gone).
    pub(crate) fn after_list_change(&mut self, cx: &mut UpdateCx) {
        if self.save_history {
            notify::save_history(&self.notifications.list, &mut self.history_saved);
        }
        self.sync_lock_info(cx);
        self.sync_panel(cx, false);
        self.invalidate_chrome(cx);
        if self.panel() == Some(Panel::Centre) {
            cx.invalidate_surface(CENTRE, Redraw::View);
        }
        if let Some(banner) = self.notifications.banner {
            if self.notifications.get(banner.id).is_none() {
                self.retire_banner(cx);
            } else {
                cx.invalidate_surface(BANNER, Redraw::View);
            }
        }
    }

    /// The invalid-configuration notification follows the config error.
    pub(crate) fn sync_config_error(&mut self, cx: &mut UpdateCx) {
        let current = self
            .notifications
            .get(notify::CONFIG_ERROR)
            .map(|notification| notification.body.clone());
        match self.config_error.clone() {
            Some(error) if current.as_deref() != Some(error.as_str()) => {
                self.notifications.remove(notify::CONFIG_ERROR);
                self.post(
                    Notification {
                        rich: notify::Rich::default(),
                        id: notify::CONFIG_ERROR,
                        app: "system".into(),
                        app_name: "Crystal".into(),
                        summary: "Invalid Crystal configuration".into(),
                        body: error,
                        at: Instant::now(),
                    },
                    cx,
                );
            }
            None if current.is_some() => {
                self.notifications.remove(notify::CONFIG_ERROR);
                self.after_list_change(cx);
            }
            _ => {}
        }
    }

    /// Hands the muted apps to the D-Bus thread, which drops their
    /// notifications without waking the shell.
    pub(crate) fn apply_notification_filter(&self) {
        let muted = &self.config.current().notifications.muted_apps;
        self.notification_filter
            .set_blocked(notify::muted_names(&self.apps, muted));
    }

    /// Opens the app a notification came from: its newest window, or a new
    /// one. Notifications from no known app open Refract.
    pub(crate) fn open_notification(&mut self, id: u32, cx: &mut UpdateCx) {
        if let Some(key) = self
            .notifications
            .get(id)
            .and_then(|notification| notification.rich.default_action.clone())
        {
            self.invoke_action(id, key, cx);
            return;
        }
        let Some(notification) = self.notifications.remove(id) else {
            return;
        };
        self.answer(
            &notification,
            crystal_ui::dbus::NotificationReply::Closed {
                id,
                reason: CLOSED_DISMISSED,
            },
        );
        self.after_list_change(cx);
        self.close_all(cx);
        let key = notification.app;
        // A crashed Crystal process that is no app: show its reports.
        if notify::is_crash(id) && !taskbar::launchable(self, &key) {
            if let Some(dir) = self.crashes.dir().map(std::path::Path::to_path_buf)
                && std::fs::create_dir_all(&dir).is_ok()
            {
                self.launch_id("crystal.lattice", &[dir.as_os_str()]);
            }
            return;
        }
        let refract_page = if key != "crystal.refract" {
            None
        } else if id == notify::THUNDERBOLT || id == notify::LOCATION_ASKED {
            Some("privacy")
        } else if notification.summary.contains("update")
            || notification.body.contains("Software Update")
        {
            Some("updates")
        } else {
            None
        };
        if let Some(page) = refract_page {
            self.launch_id(
                "crystal.refract",
                [std::ffi::OsStr::new("--page"), std::ffi::OsStr::new(page)].as_slice(),
            );
            return;
        }
        let windows: Vec<Window> = self.taskbar_windows(&key).into_iter().cloned().collect();
        let target = if self.compact() {
            windows.last()
        } else {
            windows
                .iter()
                .rev()
                .find(|window| window.workspace == self.workspace)
                .or(windows.last())
        };
        match target {
            Some(window) => {
                if !self.compact() && window.workspace != self.workspace {
                    cx.shell_request(
                        protocol::SHELL_REQ_SET_WORKSPACE,
                        vec![WireArg::Uint(window.workspace)],
                    );
                }
                cx.shell_request(
                    protocol::SHELL_REQ_ACTIVATE,
                    window_args(window.client, window.surface),
                );
            }
            None if self.apps.iter().any(|app| app.id == key) => self.launch_id(&key, &[]),
            None => self.launch_id("crystal.refract", &[]),
        }
    }
}
