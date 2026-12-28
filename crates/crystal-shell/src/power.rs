//! Power actions, ending the session, battery warnings and the automatic
//! power saver, and reading device status.

use super::*;

impl Shell {
    /// Logging out, restarting, and shutting down first check what would
    /// lose work; the end-session dialog lists it.
    pub(crate) fn power(&mut self, action: Power, cx: &mut UpdateCx) {
        if matches!(action, Power::LogOut | Power::Restart | Power::ShutDown) {
            let apps = self
                .portal
                .as_ref()
                .map(portal::Portal::logout_inhibitors)
                .unwrap_or_default()
                .into_iter()
                .map(|inhibitor| session_end::Blocker {
                    who: taskbar::display_name(self, &inhibitor.app_id).to_owned(),
                    why: inhibitor.reason,
                })
                .collect();
            // logind's inhibitors take a system-bus call: ask on a task
            // and decide when it answers.
            if !self.deterministic
                && matches!(action, Power::Restart | Power::ShutDown)
                && let Ok(task) =
                    crystal_ui::task::Task::spawn("shell-inhibitors", session_end::logind_blockers)
            {
                self.end_check = Some((action, apps, task));
                return;
            }
            self.end_session_or_now(action, apps, cx);
            return;
        }
        self.power_now(action, cx);
    }

    /// Shows the end-session dialog when anything blocks `action`, else
    /// runs it.
    pub(crate) fn end_session_or_now(
        &mut self,
        action: Power,
        mut blockers: Vec<session_end::Blocker>,
        cx: &mut UpdateCx,
    ) {
        blockers.dedup();
        if blockers.is_empty() {
            self.power_now(action, cx);
            return;
        }
        self.close_all(cx);
        self.end_session = Some(session_end::EndSession { action, blockers });
        self.sync_modal(cx);
    }

    pub(crate) fn on_end_session(&mut self, msg: session_end::EndMsg, cx: &mut UpdateCx) {
        let Some(dialog) = self.end_session.take() else {
            return;
        };
        self.sync_modal(cx);
        if msg == session_end::EndMsg::Anyway {
            self.power_now(dialog.action, cx);
        }
    }

    pub(crate) fn power_now(&mut self, action: Power, cx: &mut UpdateCx) {
        self.close_all(cx);
        if action == Power::LogOut {
            cx.shell_request(protocol::SHELL_REQ_LOGOUT, Vec::new());
            return;
        }
        if action == Power::Lock {
            cx.shell_request(protocol::SHELL_REQ_LOCK, Vec::new());
            return;
        }
        if action == Power::SwitchUser {
            cx.shell_request(protocol::SHELL_REQ_LOCK, Vec::new());
            let program = std::env::current_exe()
                .ok()
                .map(|exe| exe.with_file_name("crystal-greeter"))
                .filter(|path| path.is_file())
                .unwrap_or_else(|| "/usr/lib/crystal/crystal-greeter".into());
            let mut command = std::process::Command::new(program);
            command.arg("--switch");
            self.track(crystal_sys::process::spawn(&mut command), "crystal-greeter");
            return;
        }
        if !self.system_session {
            // A nested or headless session never acts on the machine.
            match action {
                Power::Restart | Power::ShutDown => {
                    cx.shell_request(protocol::SHELL_REQ_LOGOUT, Vec::new());
                }
                Power::Lock | Power::Sleep | Power::LogOut | Power::SwitchUser => {
                    eprintln!("crystal-shell: sleep needs a system session");
                }
            }
            return;
        }
        let system_action = match action {
            Power::Sleep => crystal_sys::power::SystemAction::Suspend,
            Power::Restart => crystal_sys::power::SystemAction::Reboot,
            Power::ShutDown => crystal_sys::power::SystemAction::PowerOff,
            Power::Lock | Power::LogOut | Power::SwitchUser => return,
        };
        match crystal_sys::power::perform(system_action) {
            Ok(Some(child)) => self.track(Ok(child), "the power helper"),
            Ok(None) => {}
            Err(error) => eprintln!("crystal-shell: power {system_action:?}: {error}"),
        }
    }

    pub(crate) fn power_menu(&mut self, from: Panel, cx: &mut UpdateCx) {
        let base = self.popover_fit(from, 0.0);
        let width = self.popover_surface_width(from) as i32;
        // Right-aligned with the panel, just above its footer (or below
        // the top status strip when Quick Settings sits at the top on phones).
        let right = (base.x + width - SHADOW_SIDE * 2 - 12) as f32;
        let anchor = if base.from_bottom {
            MenuAnchor::Above(Point::new(
                right - CONTEXT_MENU_MIN_WIDTH * 0.5,
                (base.y - 48) as f32,
            ))
        } else {
            MenuAnchor::Point(Point::new(
                right - CONTEXT_MENU_MIN_WIDTH,
                (base.y + 8) as f32,
            ))
        };
        self.open_menu(
            menu::power(std::path::Path::new("/run/crystal-greeter/socket").exists()),
            anchor,
            cx,
        );
    }

    /// Replaces the battery warning. It shows its banner even in Do not
    /// disturb: running out of power loses work.
    pub(crate) fn post_battery_warning(&mut self, summary: String, body: &str, cx: &mut UpdateCx) {
        self.notifications.remove(notify::LOW_BATTERY);
        let centre = self.panel() == Some(Panel::Centre);
        self.notifications.push(
            Notification {
                rich: notify::Rich::default(),
                id: notify::LOW_BATTERY,
                app: "battery".into(),
                app_name: "Battery".into(),
                summary,
                body: body.into(),
                at: Instant::now(),
            },
            !centre,
        );
        self.after_list_change(cx);
        if !centre {
            self.show_banner(notify::LOW_BATTERY, cx);
        }
    }

    /// Enable Power saver and show a low-battery warning popup once per
    /// discharge when battery drops to 30% (or the configured threshold).
    pub(crate) fn check_auto_saver(&mut self, cx: &mut UpdateCx) {
        let pref = self.config.current().preference("auto_saver", "30%");
        let auto_saver_threshold = match pref {
            "10%" => Some(10),
            "15%" => Some(15),
            "20%" => Some(20),
            "Never" => None,
            _ => Some(30),
        };
        match self.status.battery {
            Some(battery) if !battery.charging && battery.percent <= LOW_BATTERY_PERCENT => {
                if self.low_battery_armed {
                    self.low_battery_armed = false;
                    let enabled_saver =
                        if auto_saver_threshold.is_some() && !self.quick().power_saver {
                            self.save_quick(|quick| quick.power_saver = true);
                            self.auto_saver_armed = false;
                            true
                        } else {
                            false
                        };
                    let body = if enabled_saver || self.quick().power_saver {
                        "Power saver has been turned on. Plug in your charger soon."
                    } else {
                        "Plug in your charger soon."
                    };
                    self.post_battery_warning(
                        format!("Low battery ({}%)", battery.percent),
                        body,
                        cx,
                    );
                }
            }
            Some(battery)
                if battery.charging || battery.percent > LOW_BATTERY_PERCENT.saturating_add(5) =>
            {
                self.low_battery_armed = true;
                if battery.charging && self.notifications.remove(notify::LOW_BATTERY).is_some() {
                    self.after_list_change(cx);
                }
            }
            _ => {}
        }
        if let Some(threshold) = auto_saver_threshold {
            match self.status.battery {
                Some(battery) if !battery.charging && battery.percent <= threshold => {
                    if self.auto_saver_armed && !self.quick().power_saver {
                        self.save_quick(|quick| quick.power_saver = true);
                    }
                    self.auto_saver_armed = false;
                }
                Some(battery)
                    if battery.charging || battery.percent > threshold.saturating_add(5) =>
                {
                    self.auto_saver_armed = true;
                }
                _ => {}
            }
        }
        // Turn Power saver off automatically once charging reaches 80%.
        match self.status.battery {
            Some(battery) if battery.charging && battery.percent >= AUTO_SAVER_OFF_PERCENT => {
                if self.auto_saver_off_armed && self.quick().power_saver {
                    self.save_quick(|quick| quick.power_saver = false);
                }
                self.auto_saver_off_armed = false;
            }
            Some(battery) if !battery.charging || battery.percent < AUTO_SAVER_OFF_PERCENT - 5 => {
                self.auto_saver_off_armed = true;
            }
            _ => {}
        }
        // Safe shutdown at CRITICAL_BATTERY_PERCENT while discharging, after
        // a grace window cancelled at once if the charger is plugged in.
        match self.status.battery {
            Some(battery) if !battery.charging && battery.percent <= CRITICAL_BATTERY_PERCENT => {
                if !self.critical_shutdown_triggered && self.critical_shutdown_at.is_none() {
                    self.critical_shutdown_at = Some(Instant::now() + CRITICAL_SHUTDOWN_GRACE);
                    self.post_battery_warning(
                        format!("Critical battery ({}%)", battery.percent),
                        "Shutting down safely in 30 seconds — plug in your charger to cancel.",
                        cx,
                    );
                }
            }
            Some(battery) if battery.charging || battery.percent > CRITICAL_BATTERY_PERCENT => {
                self.critical_shutdown_at = None;
                if battery.charging || battery.percent > CRITICAL_BATTERY_PERCENT.saturating_add(5)
                {
                    self.critical_shutdown_triggered = false;
                }
            }
            _ => {}
        }
    }

    /// Reads every pending uevent; reports power-supply and backlight ones.
    /// When to re-arm kernel uevents after `power` and `backlight` events
    /// handled at `now` (`changed`: the shown status changed); `None`
    /// re-arms at once. A burst waits out [`UEVENT_COOLDOWN`]. A power
    /// event that changed nothing shown, or one within [`UEVENT_CHATTY`] of
    /// the last, is a chatty battery driver (some report every half
    /// second): uevents then stay disarmed until the minute, which reads
    /// the battery anyway.
    pub(crate) fn uevent_rearm_at(
        &mut self,
        power: bool,
        backlight: bool,
        changed: bool,
        now: Instant,
    ) -> Option<Instant> {
        if !power && !backlight {
            return None;
        }
        let chatty = power
            && (!changed && !backlight
                || self
                    .last_power_uevent
                    .is_some_and(|last| now.duration_since(last) < UEVENT_CHATTY));
        if power {
            self.last_power_uevent = Some(now);
        }
        Some(if chatty {
            self.next_minute
        } else {
            now + UEVENT_COOLDOWN
        })
    }

    pub(crate) fn drain_uevents(&mut self) -> (bool, bool) {
        let mut power = false;
        let mut backlight = false;
        if let Some(uevents) = self.uevents.as_mut() {
            loop {
                match uevents.read() {
                    Ok(Some(event)) => match event.subsystem.as_str() {
                        "power_supply" => power = true,
                        "backlight" => backlight = true,
                        _ => {}
                    },
                    Ok(None) => break,
                    Err(error) => {
                        eprintln!("crystal-shell: uevents unavailable: {error}");
                        self.uevents = None;
                        break;
                    }
                }
            }
        }
        (power, backlight)
    }

    /// Whether the usage figures refresh every [`USAGE_REFRESH`]: only while
    /// the usage panel is open. The closed tray updates on the minute, on
    /// mains power too, so an idle desktop keeps the CPU in deep sleep.
    /// Phones show no usage applet at all.
    pub(crate) fn usage_live(&self) -> bool {
        !self.deterministic && !self.compact() && self.panel() == Some(Panel::Usage)
    }

    pub(crate) fn refresh_device_status(
        &mut self,
        power: bool,
        backlight: bool,
        cx: &mut UpdateCx,
    ) -> bool {
        let mut changed = false;
        if power {
            changed |= self.status.refresh_power();
            self.check_auto_saver(cx);
            self.sync_wallpaper(cx);
            // Plugging in resumes the open usage panel's refresh.
            if self.next_usage.is_none() && self.usage_live() {
                self.next_usage = Some(Instant::now() + USAGE_REFRESH);
            }
        }
        if backlight && self.dragging_brightness.is_none() {
            changed |= self.status.refresh_backlight();
        }
        changed
    }
}
