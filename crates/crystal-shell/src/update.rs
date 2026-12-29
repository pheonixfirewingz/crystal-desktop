//! Shell messages, one function a part of the shell.

use super::*;

impl Shell {
    /// Taskbar buttons, workspaces, pinned-app drags, and the tray.
    pub(crate) fn update_taskbar(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Workspace(index) => {
                if self.compact() {
                    return Redraw::None;
                }
                cx.shell_request(
                    protocol::SHELL_REQ_SET_WORKSPACE,
                    vec![WireArg::Uint(index)],
                );
            }
            Msg::WorkspaceStep(step) => {
                if self.compact() {
                    return Redraw::None;
                }
                let next = (self.workspace as i32 + step).clamp(0, 8) as u32;
                if next != self.workspace {
                    cx.shell_request(protocol::SHELL_REQ_SET_WORKSPACE, vec![WireArg::Uint(next)]);
                }
            }
            Msg::ToggleLayout => {
                self.set_layout(self.layout.toggled(), cx);
            }
            Msg::OpenOverview => {
                self.set_panel(None, cx);
                cx.shell_request(protocol::SHELL_REQ_OPEN_OVERVIEW, Vec::new());
            }
            Msg::ShowDesktop => {
                self.set_panel(None, cx);
                cx.shell_request(protocol::SHELL_REQ_SHOW_DESKTOP, Vec::new());
            }
            Msg::TaskbarApp(key) => {
                if std::mem::take(&mut self.swallow_taskbar_click) {
                    return Redraw::None;
                }
                self.taskbar_click(&key, cx);
            }
            Msg::TaskbarPress(key) => {
                self.swallow_taskbar_click = false;
                self.taskbar_drag = taskbar::Drag::start(self, key);
                return Redraw::None;
            }
            // Drags follow the surface pointer: the pressed app moves under it.
            Msg::TaskbarPointerDown(point) => {
                let x = cx.pointer().unwrap_or(point).x;
                if let Some(drag) = &mut self.taskbar_drag {
                    drag.press(x);
                }
                return Redraw::None;
            }
            Msg::TaskbarDragMove(point) => {
                let x = cx.pointer().unwrap_or(point).x;
                let now = Instant::now();
                let before = self.taskbar_drawn(now);
                let Some(drag) = &mut self.taskbar_drag else {
                    return Redraw::None;
                };
                if drag.motion(x) {
                    let key = drag.key().to_owned();
                    self.slide_taskbar(&before, now, Some(&key));
                }
                if self.taskbar_drag.as_ref().is_some_and(taskbar::Drag::moved) {
                    if self.taskbar_hover.take().is_some() {
                        self.update_taskbar_magnify(now);
                    }
                    return Redraw::View;
                }
                return Redraw::None;
            }
            Msg::TaskbarDragEnd(point) => {
                let x = cx.pointer().unwrap_or(point).x;
                let now = Instant::now();
                let Some(drag) = &mut self.taskbar_drag else {
                    return Redraw::None;
                };
                drag.motion(x);
                // Where it was let go, so it settles into its slot.
                let before = self.taskbar_drawn(now);
                let Some(drag) = self.taskbar_drag.take() else {
                    return Redraw::None;
                };
                if !drag.moved() {
                    return Redraw::None;
                }
                self.swallow_taskbar_click = true;
                self.move_taskbar_pin(drag.key(), drag.slot());
                self.slide_taskbar(&before, now, None);
            }
            Msg::TaskbarHover(key) => {
                if self.compact() || self.taskbar_drag.as_ref().is_some_and(taskbar::Drag::moved) {
                    return Redraw::None;
                }
                if self.taskbar_hover.as_deref() == Some(key.as_str()) {
                    return Redraw::None;
                }
                self.taskbar_hover = Some(key);
                self.update_taskbar_magnify(Instant::now());
            }
            Msg::TaskbarUnhover(key) => {
                if self.taskbar_hover.as_deref() != Some(key.as_str()) {
                    return Redraw::None;
                }
                self.taskbar_hover = None;
                self.update_taskbar_magnify(Instant::now());
            }
            Msg::TaskbarNew(key) => {
                self.close_menu(cx);
                self.launch_id(&key, &[]);
            }
            Msg::TaskbarMenu(key) => {
                self.open_menu(
                    menu::taskbar_app(self, &key),
                    MenuAnchor::Above(taskbar::app_menu_anchor(self, &key)),
                    cx,
                );
            }
            Msg::TrayActivate(key) => {
                let anchor = taskbar::tray_menu_anchor(self, &key);
                self.close_all(cx);
                if let Some(tray) = &mut self.tray {
                    tray.activate(&key, anchor);
                }
            }
            Msg::TraySecondary(key) => {
                let anchor = taskbar::tray_menu_anchor(self, &key);
                self.close_all(cx);
                if let Some(tray) = &mut self.tray {
                    tray.secondary_activate(&key, anchor);
                }
            }
            Msg::TrayMenu(key) => {
                let anchor = taskbar::tray_menu_anchor(self, &key);
                self.close_all(cx);
                if let Some(tray) = &mut self.tray {
                    tray.open_menu(&key, anchor);
                }
            }
            Msg::Layout(mode) => self.set_layout(mode, cx),
            _ => return Redraw::None,
        }
        Redraw::View
    }

    /// Opening Start, Quick Settings, usage, and the centre, and their items.
    pub(crate) fn update_panels(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::StartButton => {
                let open = self.panel() == Some(Panel::Start);
                self.set_panel((!open).then_some(Panel::Start), cx);
            }
            Msg::StartAppMenu(key) => {
                let base = self.popover_fit(Panel::Start, 0.0);
                let width = self.popover_surface_width(Panel::Start) as f32;
                let anchor = MenuAnchor::Point(Point::new(
                    base.x as f32 + (width - CONTEXT_MENU_MIN_WIDTH) * 0.5,
                    (base.y - 220) as f32,
                ));
                self.open_menu(menu::taskbar_app(self, &key), anchor, cx);
            }
            Msg::StatusButton => {
                let open = self.panel() == Some(Panel::Quick);
                if !open {
                    self.refresh_on_open();
                }
                self.set_panel((!open).then_some(Panel::Quick), cx);
            }
            Msg::UsageButton => {
                let open = self.panel() == Some(Panel::Usage);
                if !open && self.usage.sample(&self.apps, self.deterministic) {
                    self.invalidate_chrome(cx);
                }
                cx.invalidate_surface(USAGE, Redraw::View);
                self.set_panel((!open).then_some(Panel::Usage), cx);
            }
            Msg::ClockButton => {
                let open = self.panel() == Some(Panel::Centre);
                self.set_panel((!open).then_some(Panel::Centre), cx);
            }
            Msg::Run(item) => self.run_item(item, cx),
            Msg::StartAllApps(show) => {
                self.start.all_apps = show;
                self.start.selection = None;
                self.load_start_logos();
                cx.invalidate_surface(START, Redraw::View);
            }
            Msg::StartPower => self.power_menu(Panel::Start, cx),
            Msg::QuickPower => self.power_menu(Panel::Quick, cx),
            Msg::OpenSettings => {
                self.set_panel(None, cx);
                self.launch_id("crystal.refract", &[]);
            }
            _ => return Redraw::None,
        }
        Redraw::View
    }

    /// Quick Settings toggles and sliders.
    pub(crate) fn update_quick(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Toggle(toggle @ (Toggle::Vpn | Toggle::Hotspot)) => {
                let preferred = self.config.current().preference("vpn", "").to_owned();
                let Some(radios) = &mut self.radios else {
                    return Redraw::None;
                };
                let result = if toggle == Toggle::Vpn {
                    radios.toggle_vpn(&preferred).map(|on| {
                        // Remember the VPN for the next time.
                        if let Some(id) = on.filter(|id| *id != preferred) {
                            let mut config = self.config.current().clone();
                            config.preferences.insert("vpn".into(), id);
                            if let Err(error) = self.config.save(config) {
                                eprintln!("crystal-shell: cannot save the configuration: {error}");
                            }
                        }
                    })
                } else {
                    radios.toggle_hotspot()
                };
                if let Err(error) = result {
                    eprintln!("crystal-shell: cannot switch the connection: {error}");
                }
                self.invalidate_chrome(cx);
            }
            Msg::Toggle(toggle) => {
                let wifi = !self.wifi_on();
                let bluetooth = !self.bluetooth_on().unwrap_or(self.quick().bluetooth);
                // Switch the service; its signal confirms the change to every
                // surface. The config records the choice for the next start.
                let result = match (&mut self.radios, toggle) {
                    (Some(radios), Toggle::Wifi) => radios.set_wifi(wifi),
                    (Some(radios), Toggle::Bluetooth) => radios.set_bluetooth(bluetooth),
                    _ => Ok(()),
                };
                if let Err(error) = result {
                    eprintln!("crystal-shell: cannot switch the radio: {error}");
                }
                self.save_quick(|quick| match toggle {
                    Toggle::Wifi => quick.wifi = wifi,
                    Toggle::Bluetooth => quick.bluetooth = bluetooth,
                    Toggle::Vpn | Toggle::Hotspot => {}
                    Toggle::DoNotDisturb => quick.do_not_disturb = !quick.do_not_disturb,
                    Toggle::PowerSaver => quick.power_saver = !quick.power_saver,
                    Toggle::BlockSleep => quick.block_sleep = !quick.block_sleep,
                });
                if toggle == Toggle::BlockSleep {
                    self.show_osd(
                        osd::Osd::new(
                            osd::Kind::BlockSleep,
                            0,
                            !self.quick().block_sleep,
                            Instant::now(),
                        ),
                        cx,
                    );
                }
                self.invalidate_chrome(cx);
                if self.panel() == Some(Panel::Centre) {
                    cx.invalidate_surface(CENTRE, Redraw::View);
                }
            }
            Msg::Brightness(fraction) => {
                let min = f32::from(crystal_config::MIN_BRIGHTNESS);
                let percent = (min + fraction * (100.0 - min)).round() as u8;
                if self.dragging_brightness != Some(percent) {
                    self.dragging_brightness = Some(percent);
                    self.levels
                        .preview(levels::Change::Brightness(percent), Instant::now());
                }
            }
            Msg::BrightnessDone => {
                self.levels.release();
                if let Some(percent) = self.dragging_brightness.take() {
                    self.status.refresh_backlight();
                    self.save_quick(|quick| quick.brightness = percent);
                }
            }
            Msg::Volume(fraction) => {
                let percent = (fraction * 100.0).round() as u8;
                if self.dragging_volume != Some(percent) {
                    self.dragging_volume = Some(percent);
                    if let Some(sink) = self.status.sink.clone() {
                        self.levels
                            .preview(levels::Change::Volume(sink, percent), Instant::now());
                    }
                }
            }
            Msg::VolumeDone => {
                self.levels.release();
                if let Some(percent) = self.dragging_volume.take() {
                    if self.pulse.is_none() {
                        self.status.refresh_sink();
                    }
                    self.save_quick(|quick| quick.volume = percent);
                    if !self.status.muted() {
                        self.play_volume_feedback();
                    }
                }
            }
            _ => return Redraw::None,
        }
        Redraw::View
    }

    /// The banner and the centre's notification cards.
    pub(crate) fn update_notifications(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::BannerOpen => {
                if let Some(banner) = self.notifications.banner {
                    self.open_notification(banner.id, cx);
                }
                return Redraw::None;
            }
            Msg::BannerDismiss => {
                self.retire_banner(cx);
                return Redraw::None;
            }
            Msg::BannerSwipe(_, dy) => {
                if dy < -notify::SWIPE_DISMISS {
                    self.retire_banner(cx);
                }
                return Redraw::None;
            }
            Msg::BannerHover(hovered) => {
                let time = self.banner_time();
                let critical = self
                    .notifications
                    .banner
                    .is_some_and(|banner| self.is_critical(banner.id));
                let Some(banner) = self.notifications.banner.as_mut() else {
                    return Redraw::None;
                };
                if banner.hovered == hovered {
                    return Redraw::None;
                }
                banner.hovered = hovered;
                if !banner.leaving && !critical {
                    // Hover pauses the deadline; leaving restarts it.
                    banner.deadline = (!hovered).then(|| Instant::now() + time);
                }
                cx.invalidate_surface(BANNER, Redraw::View);
                return Redraw::None;
            }
            Msg::CardOpen(id) => {
                self.open_notification(id, cx);
                return Redraw::None;
            }
            Msg::CardDismiss(id) => self.dismiss(vec![id], cx),
            Msg::CardHover(id) => self.notifications.hovered = Some(id),
            Msg::CardUnhover(id) => {
                if self.notifications.hovered == Some(id) {
                    self.notifications.hovered = None;
                }
            }
            Msg::Expand(app) => self.notifications.toggle_expanded(&app, true),
            Msg::Collapse(app) => self.notifications.toggle_expanded(&app, false),
            Msg::ClearApp(app) => {
                let ids = self
                    .notifications
                    .list
                    .iter()
                    .filter(|notification| notification.app == app)
                    .map(|notification| notification.id)
                    .collect();
                self.dismiss(ids, cx);
            }
            Msg::ClearAll => {
                let ids = self.notifications.list.iter().map(|n| n.id).collect();
                self.dismiss(ids, cx);
            }
            Msg::NotificationAction(id, index) => {
                let key = self
                    .notifications
                    .get(id)
                    .and_then(|notification| notification.rich.actions.get(index))
                    .map(|(key, _)| key.clone());
                if let Some(key) = key {
                    self.invoke_action(id, key, cx);
                }
                return Redraw::None;
            }
            Msg::ReplyStart(id) => {
                self.notifications.replying = Some((id, String::new()));
                // Replies are typed in the centre, which takes the keyboard.
                if self.panel() != Some(Panel::Centre) {
                    self.set_panel(Some(Panel::Centre), cx);
                }
                self.sync_panel(cx, false);
                cx.invalidate_surface(CENTRE, Redraw::View);
                return Redraw::None;
            }
            Msg::ReplySend => {
                self.send_reply(cx);
                return Redraw::None;
            }
            _ => return Redraw::None,
        }
        Redraw::View
    }

    /// The centre's Today tab: calendar, timer, alarm.
    pub(crate) fn update_today(&mut self, msg: Msg) -> Redraw {
        match msg {
            Msg::CentreTab(tab) => {
                self.notifications.tab = tab;
                if tab == notify::CentreTab::Today {
                    if let Some(state) = &mut self.today {
                        state.reset_month();
                    }
                    self.refresh_today();
                }
            }
            Msg::MonthStep(step) => {
                if let Some(state) = &mut self.today {
                    state.step_month(step);
                }
            }
            Msg::Timer(minutes) => {
                if let Some(state) = &mut self.today {
                    match minutes {
                        Some(minutes) => state.start_timer(minutes),
                        None => state.timer = None,
                    }
                }
            }
            Msg::Alarm(change) => {
                let current = self.config.current();
                let (hour, minute) =
                    calendar::parse_alarm(current.preference("alarm_time", "07:00"))
                        .unwrap_or((7, 0));
                let mut config = current.clone();
                match change {
                    None => {
                        let on = current.preference("alarm", "off") == "on";
                        config
                            .preferences
                            .insert("alarm".into(), if on { "off" } else { "on" }.into());
                        config
                            .preferences
                            .insert("alarm_time".into(), format!("{hour:02}:{minute:02}"));
                    }
                    Some(delta) => {
                        let total =
                            (i64::from(hour * 60 + minute) + i64::from(delta)).rem_euclid(1440);
                        config.preferences.insert(
                            "alarm_time".into(),
                            format!("{:02}:{:02}", total / 60, total % 60),
                        );
                    }
                }
                if let Err(error) = self.config.save(config) {
                    eprintln!("crystal-shell: cannot save the alarm: {error}");
                }
                self.alarm_rang = None;
            }
            _ => return Redraw::None,
        }
        Redraw::View
    }

    /// Clipboard history (`Super+V`).
    pub(crate) fn update_clipboard(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::ClipboardPaste(id) => {
                self.paste_clipboard_item(id, cx);
            }
            Msg::ClipboardPin(id, pinned) => {
                let mut args = u64_args(id).to_vec();
                args.push(WireArg::Uint(u32::from(pinned)));
                cx.shell_request(protocol::SHELL_REQ_CLIPBOARD_PIN, args);
            }
            Msg::ClipboardDelete(id) => {
                cx.shell_request(protocol::SHELL_REQ_CLIPBOARD_DELETE, u64_args(id).to_vec());
            }
            Msg::ClipboardClear => {
                cx.shell_request(protocol::SHELL_REQ_CLIPBOARD_CLEAR, Vec::new());
            }
            _ => {}
        }
        Redraw::None
    }
}
