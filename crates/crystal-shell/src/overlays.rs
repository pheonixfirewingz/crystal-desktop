//! The notification banner, the level and state OSD, and the volume and
//! brightness keys that drive it.

use super::*;

impl Shell {
    pub(crate) fn banner_time(&self) -> Duration {
        self.config.current().notifications.banner_time()
    }

    pub(crate) fn motion_duration(&self, duration: Duration) -> Duration {
        if self.animations() {
            duration
        } else {
            Duration::ZERO
        }
    }

    /// Shows notification `id` in the banner, replacing whatever it showed
    /// (that one is already in the centre's list).
    pub(crate) fn show_banner(&mut self, id: u32, cx: &mut UpdateCx) {
        let now = Instant::now();
        let hovered = self
            .notifications
            .banner
            .is_some_and(|banner| banner.hovered && !banner.leaving);
        self.notifications.banner = Some(Banner {
            id,
            // A critical notification stays until the user dismisses it.
            deadline: (!hovered && !self.is_critical(id)).then(|| now + self.banner_time()),
            hovered,
            leaving: false,
        });
        self.banner_fade = Tween::settled(0.0);
        self.banner_fade
            .retarget(1.0, now, self.motion_duration(BANNER_IN_DURATION), RESOLVED);
        cx.invalidate_surface(BANNER, Redraw::View);
        self.play_alert();
        self.animate(now, cx);
    }

    /// The alert chosen in Refract › Sound, played as a banner appears.
    pub(crate) fn play_alert(&self) {
        if self.deterministic {
            return;
        }
        let alert = self.config.current().preference("alert_sound", "crystal");
        if let Err(error) = crystal_ui::sound::Alert::from_preference(alert).play() {
            eprintln!("crystal-shell: cannot play the alert sound: {error}");
        }
    }

    /// Sends the banner to the centre: it lifts away (220ms) and unmaps.
    pub(crate) fn retire_banner(&mut self, cx: &mut UpdateCx) {
        let now = Instant::now();
        let duration = self.motion_duration(BANNER_OUT_DURATION);
        let Some(banner) = self.notifications.banner.as_mut() else {
            return;
        };
        if banner.leaving {
            return;
        }
        banner.leaving = true;
        banner.deadline = None;
        let id = banner.id;
        if self
            .notifications
            .get(id)
            .is_some_and(|notification| notification.rich.transient)
            && let Some(notification) = self.notifications.remove(id)
        {
            self.answer(
                &notification,
                crystal_ui::dbus::NotificationReply::Closed {
                    id,
                    reason: CLOSED_EXPIRED,
                },
            );
            self.invalidate_chrome(cx);
        }
        self.banner_fade.retarget(0.0, now, duration, RESOLVED);
        self.animate(now, cx);
    }

    pub(crate) fn banner_fit(&self, value: f32, leaving: bool) -> Fit {
        let compact = self.compact();
        let width = notify::widths(self.output.0, compact).0 as i32;
        let top = if compact {
            notify::COMPACT_SIDE
        } else {
            notify::TOP
        };
        let travel = if leaving {
            notify::BANNER_LIFT
        } else {
            notify::BANNER_DROP
        };
        Fit {
            x: (self.output.0 as i32 - width) / 2 - SHADOW_SIDE,
            y: top - SHADOW_TOP - ((1.0 - value) * travel).round() as i32,
            from_bottom: false,
        }
    }

    /// Maps, moves, fades, and unmaps the banner surface. Returns whether it
    /// still moves. Nothing happens until the output size is known.
    pub(crate) fn animate_banner(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        let Some(banner) = self.notifications.banner else {
            if self.banner_mapped {
                self.banner_mapped = false;
                cx.close_surface(BANNER);
            }
            return false;
        };
        if self.output.0 == 0 {
            return false;
        }
        let running = self.banner_fade.is_active(now);
        if banner.leaving && !running {
            self.notifications.banner = None;
            self.banner_mapped = false;
            cx.close_surface(BANNER);
            return false;
        }
        if !self.banner_mapped {
            self.banner_mapped = true;
            let width = notify::widths(self.output.0, self.compact()).0;
            cx.open_surface(
                BANNER,
                Self::shell_spec(
                    BANNER,
                    protocol::ROLE_NOTIFICATION,
                    (width + SHADOW_SIDE as u32 * 2, 1),
                    (0, 0),
                ),
            );
        }
        let value = self.banner_fade.value(now);
        cx.set_surface_opacity(BANNER, value);
        cx.fit_surface(BANNER, self.banner_fit(value, banner.leaving));
        running
    }

    // ── Media keys and the level OSD ────────────────────────────────────

    /// A volume, microphone, or brightness key the compositor forwarded.
    pub(crate) fn on_media_key(&mut self, key: u32, cx: &mut UpdateCx) {
        if let Some(command) = media::Command::from_key(key) {
            if let Some(media) = &mut self.media {
                media.send(command);
            }
            return;
        }
        let (kind, level, muted) = match key {
            osd::KEY_MUTE | osd::KEY_VOLUME_DOWN | osd::KEY_VOLUME_UP => self.volume_key(key),
            osd::KEY_MIC_MUTE => {
                if !self.deterministic {
                    // The OSD shows when the worker answers.
                    self.levels.send(levels::Change::ToggleMicrophone);
                    return;
                }
                (osd::Kind::Microphone, 0, true)
            }
            osd::KEY_BRIGHTNESS_DOWN | osd::KEY_BRIGHTNESS_UP => {
                self.brightness_key(key == osd::KEY_BRIGHTNESS_UP)
            }
            _ => return,
        };
        self.show_level_osd(kind, level, muted, cx);
    }

    pub(crate) fn show_level_osd(
        &mut self,
        kind: osd::Kind,
        level: u8,
        muted: bool,
        cx: &mut UpdateCx,
    ) {
        self.show_osd(osd::Osd::new(kind, level, muted, Instant::now()), cx);
        self.invalidate_chrome(cx);
        cx.invalidate_surface(QUICK, Redraw::View);
    }

    /// The levels worker answered: the microphone key's result.
    pub(crate) fn on_levels_answers(&mut self, cx: &mut UpdateCx) {
        for answer in self.levels.answers() {
            match answer {
                levels::Answer::Microphone(Some(muted)) => {
                    self.show_level_osd(osd::Kind::Microphone, 0, muted, cx);
                }
                levels::Answer::Microphone(None) => {
                    self.show_level_osd(osd::Kind::NoMicrophone, 0, true, cx);
                }
            }
        }
    }

    pub(crate) fn volume_key(&mut self, key: u32) -> (osd::Kind, u8, bool) {
        if self.pulse.is_none() && !self.deterministic {
            self.status.refresh_sink();
        }
        let Some(mut sink) = self.status.sink.clone() else {
            return (osd::Kind::NoOutput, 0, true);
        };
        let current = sink.percent().min(150) as u8;
        let (level, muted) = match key {
            osd::KEY_MUTE => (current, !sink.muted),
            // Raising the volume unmutes; lowering it keeps the mute.
            osd::KEY_VOLUME_UP => (osd::step(current, true, 0), false),
            _ => (osd::step(current, false, 0), sink.muted),
        };
        if !self.deterministic {
            if level != current {
                self.levels
                    .send(levels::Change::Volume(sink.clone(), level));
            }
            if muted != sink.muted {
                self.levels.send(levels::Change::Muted(sink.clone(), muted));
            }
            if !muted && key != osd::KEY_MUTE {
                self.play_volume_feedback();
            }
        }
        // Shown at once; the subscription event confirms it.
        let volume = crystal_ui::pulse::percent_volume(u32::from(level));
        sink.volumes
            .iter_mut()
            .for_each(|channel| *channel = volume);
        sink.muted = muted;
        self.status.sink = Some(sink);
        if level <= 100 {
            self.unsaved_volume = Some(level);
        }
        (osd::Kind::Volume, level.min(100), muted)
    }

    pub(crate) fn brightness_key(&mut self, up: bool) -> (osd::Kind, u8, bool) {
        let Some(current) = self.status.brightness else {
            return (osd::Kind::NoBacklight, 0, false);
        };
        let level = osd::step(current, up, crystal_config::MIN_BRIGHTNESS);
        if level != current && !self.deterministic {
            self.set_brightness(level);
        }
        self.status.brightness = Some(level);
        self.unsaved_brightness = Some(level);
        (osd::Kind::Brightness, level, false)
    }

    /// The tick after a volume change, when Refract › Sound enables it.
    pub(crate) fn play_volume_feedback(&self) {
        if !self.deterministic
            && self.config.current().preference("volume_feedback", "on") == "on"
            && let Err(error) = crystal_ui::sound::play_feedback()
        {
            eprintln!("crystal-shell: cannot play volume feedback: {error}");
        }
    }

    /// Shows `next`, replacing what the OSD showed. A showing or leaving
    /// OSD updates in place instead of fading in again.
    pub(crate) fn show_osd(&mut self, next: osd::Osd, cx: &mut UpdateCx) {
        let now = Instant::now();
        let showing = self.osd.is_some_and(|osd| !osd.leaving());
        self.osd = Some(next);
        if !showing {
            self.osd_fade
                .retarget(1.0, now, self.motion_duration(BANNER_IN_DURATION), RESOLVED);
        }
        cx.invalidate_surface(OSD, Redraw::View);
        self.animate(now, cx);
    }

    /// Fades the OSD out and saves the levels keys changed.
    pub(crate) fn retire_osd(&mut self, now: Instant, cx: &mut UpdateCx) {
        let Some(osd) = self.osd.as_mut() else {
            return;
        };
        osd.deadline = None;
        self.osd_fade.retarget(
            0.0,
            now,
            self.motion_duration(BANNER_OUT_DURATION),
            RESOLVED,
        );
        let volume = self.unsaved_volume.take();
        let brightness = self.unsaved_brightness.take();
        if volume.is_some() || brightness.is_some() {
            self.save_quick(|quick| {
                if let Some(volume) = volume {
                    quick.volume = volume;
                }
                if let Some(brightness) = brightness {
                    quick.brightness = brightness;
                }
            });
        }
        self.animate(now, cx);
    }

    /// Centred above the taskbar, or below the phone status bar; it rises
    /// into place as it fades in.
    pub(crate) fn osd_fit(&self, value: f32) -> Fit {
        let x = (self.output.0 as i32 - osd::WIDTH as i32) / 2 - SHADOW_SIDE;
        let rise = ((1.0 - value) * POPOVER_RISE).round() as i32;
        if self.compact() {
            Fit {
                x,
                y: Theme::PHONE_STATUS_HEIGHT as i32 + osd::GAP - SHADOW_TOP - rise,
                from_bottom: false,
            }
        } else {
            Fit {
                x,
                y: self.output.1 as i32 - Theme::TASKBAR_RESERVE as i32 + SHADOW_BOTTOM + rise,
                from_bottom: true,
            }
        }
    }

    /// Maps, fades, and unmaps the OSD surface. Returns whether it still
    /// moves.
    pub(crate) fn animate_osd(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        let Some(osd) = self.osd else {
            if self.osd_mapped {
                self.osd_mapped = false;
                cx.close_surface(OSD);
            }
            return false;
        };
        if self.output.0 == 0 {
            return false;
        }
        let running = self.osd_fade.is_active(now);
        if osd.leaving() && !running {
            self.osd = None;
            self.osd_mapped = false;
            cx.close_surface(OSD);
            return false;
        }
        if !self.osd_mapped {
            self.osd_mapped = true;
            cx.open_surface(
                OSD,
                Self::shell_spec(
                    OSD,
                    protocol::ROLE_NOTIFICATION,
                    (osd::WIDTH + SHADOW_SIDE as u32 * 2, 1),
                    (0, 0),
                ),
            );
        }
        let value = self.osd_fade.value(now);
        cx.set_surface_opacity(OSD, value);
        cx.fit_surface(OSD, self.osd_fit(value));
        running
    }

    // ── Notification events ─────────────────────────────────────────────
}
