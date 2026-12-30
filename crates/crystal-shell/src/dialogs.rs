//! The modal dialogs: polkit authentication and the portal's dialogs.

use super::*;

impl Shell {
    /// Opens, updates, or closes the shared `MODAL` overlay surface whenever
    /// Polkit or a portal dialog becomes active or finishes.
    pub(crate) fn sync_modal(&mut self, cx: &mut UpdateCx) {
        let want_open = self.polkit_modal.is_some()
            || !self.agent_prompts.is_empty()
            || self.portal_dialog.is_some()
            || self.end_session.is_some();
        if want_open {
            if self.menu.take().is_some() {
                cx.close_surface(MENU);
            }
            if !self.modal_mapped {
                self.modal_mapped = true;
                cx.open_surface(
                    MODAL,
                    Self::shell_spec(MODAL, protocol::ROLE_OVERLAY, self.output, (0, 0)),
                );
            }
            cx.invalidate_surface(MODAL, Redraw::View);
        } else if self.modal_mapped {
            self.modal_mapped = false;
            cx.close_surface(MODAL);
        }
        self.sync_panel(cx, false);
    }

    pub(crate) fn handle_polkit_msg(&mut self, msg: polkit::PolkitMsg, cx: &mut UpdateCx) {
        match msg {
            polkit::PolkitMsg::Submit => {
                if let Some(modal) = &mut self.polkit_modal
                    && !modal.busy
                {
                    let cookie = modal.request.cookie.clone();
                    let username = modal.username().to_owned();
                    let password = modal.take_password();
                    modal.submitted();
                    if let Some(agent) = &self.polkit {
                        agent.submit(cookie, username, password);
                    }
                    cx.invalidate_surface(MODAL, Redraw::View);
                }
            }
            polkit::PolkitMsg::Cancel => {
                if let Some(modal) = self.polkit_modal.take()
                    && let Some(agent) = &self.polkit
                {
                    agent.cancel(modal.request.cookie);
                }
                self.sync_modal(cx);
            }
            polkit::PolkitMsg::NextIdentity => {
                if let Some(modal) = &mut self.polkit_modal {
                    modal.next_identity();
                    cx.invalidate_surface(MODAL, Redraw::View);
                }
            }
            polkit::PolkitMsg::ToggleReveal => {
                if let Some(modal) = &mut self.polkit_modal {
                    modal.toggle_reveal();
                    cx.invalidate_surface(MODAL, Redraw::View);
                }
            }
            polkit::PolkitMsg::Field(event) => {
                if let Some(modal) = &mut self.polkit_modal {
                    let redraw = modal.pointer(event, cx.modifiers().shift);
                    if redraw != Redraw::None {
                        cx.invalidate_surface(MODAL, redraw);
                    }
                }
            }
        }
    }

    pub(crate) fn apply_portal_dialog_outcome(
        &mut self,
        outcome: portal::DialogOutcome,
        cx: &mut UpdateCx,
    ) {
        match outcome {
            portal::DialogOutcome::Unchanged => {}
            portal::DialogOutcome::Changed => {
                cx.invalidate_surface(MODAL, Redraw::View);
            }
            portal::DialogOutcome::FilePicked { handle, paths } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_file_chooser(handle, paths);
                }
                self.sync_modal(cx);
            }
            portal::DialogOutcome::AppChosen { handle, choice } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_app_chooser(handle, choice);
                }
                self.sync_modal(cx);
            }
            portal::DialogOutcome::Access { handle, approved } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_access(handle, approved);
                }
                self.sync_modal(cx);
            }
            portal::DialogOutcome::Print { handle, settings } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_print(handle, settings);
                }
                self.sync_modal(cx);
            }
        }
    }

    pub(crate) fn drain_polkit(&mut self, cx: &mut UpdateCx) {
        let events = self
            .polkit
            .as_ref()
            .map(polkit::PolkitAgent::drain)
            .unwrap_or_default();
        for event in events {
            match event {
                polkit::PolkitEvent::Begin(req) => {
                    self.polkit_modal = Some(polkit::PolkitModal::new(req));
                    self.sync_modal(cx);
                }
                polkit::PolkitEvent::Cancel { cookie }
                | polkit::PolkitEvent::Dismiss { cookie } => {
                    if self
                        .polkit_modal
                        .as_ref()
                        .is_some_and(|m| m.request.cookie == cookie)
                    {
                        self.polkit_modal = None;
                        self.sync_modal(cx);
                    }
                }
                polkit::PolkitEvent::Failed { cookie, error } => {
                    if let Some(modal) = &mut self.polkit_modal
                        && modal.request.cookie == cookie
                    {
                        modal.fail(error);
                        cx.invalidate_surface(MODAL, Redraw::View);
                    }
                }
                polkit::PolkitEvent::Prompt { cookie, text, echo } => {
                    if let Some(modal) = &mut self.polkit_modal
                        && modal.request.cookie == cookie
                    {
                        modal.ask(text, echo);
                        cx.invalidate_surface(MODAL, Redraw::View);
                    }
                }
                polkit::PolkitEvent::Message {
                    cookie,
                    text,
                    error,
                } => {
                    if let Some(modal) = &mut self.polkit_modal
                        && modal.request.cookie == cookie
                    {
                        modal.message(text, error);
                        cx.invalidate_surface(MODAL, Redraw::View);
                    }
                }
            }
        }
    }

    pub(crate) fn drain_portal(&mut self, cx: &mut UpdateCx) {
        let events = self
            .portal
            .as_ref()
            .map(portal::Portal::drain)
            .unwrap_or_default();
        for event in events {
            match event {
                portal::PortalEvent::OpenFileChooser(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_file_request(req));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::OpenAppChooser(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_app_chooser_request(
                        req, &self.apps,
                    ));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::UpdateAppChooser { handle, choices } => {
                    if self.portal_dialog.as_mut().is_some_and(|d| {
                        d.update_app_chooser_choices(&handle, &choices, &self.apps)
                    }) {
                        cx.invalidate_surface(MODAL, Redraw::View);
                    }
                }
                portal::PortalEvent::ConfirmAccess(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_access_request(req));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::OpenPrintDialog(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_print_request(req));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::SetWallpaper(path) => {
                    let mut cfg = self.config.current().clone();
                    cfg.wallpaper = path.to_string_lossy().into_owned();
                    if let Err(error) = self.config.save(cfg) {
                        eprintln!("crystal-shell: cannot save the wallpaper: {error}");
                    }
                    self.sync_wallpaper(cx);
                }
                portal::PortalEvent::CloseDialog { handle } => {
                    if self
                        .portal_dialog
                        .as_ref()
                        .is_some_and(|d| d.handle() == handle)
                    {
                        self.portal_dialog = None;
                        self.sync_modal(cx);
                    }
                }
                portal::PortalEvent::AddNotification {
                    app_id,
                    id,
                    title,
                    body,
                    buttons,
                    default_action,
                    critical,
                } => {
                    let key = (app_id.clone(), id.clone());
                    let notif_id = *self.portal_notif_ids.entry(key).or_insert_with(|| {
                        let next = self.next_portal_notif_id;
                        self.next_portal_notif_id =
                            self.next_portal_notif_id.wrapping_add(1).max(0x8000_0000);
                        next
                    });
                    let incoming = crystal_ui::dbus::IncomingNotification {
                        id: notif_id,
                        app: app_id.clone(),
                        summary: title,
                        body,
                        actions: buttons,
                        urgency: if critical {
                            crystal_ui::dbus::Urgency::Critical
                        } else {
                            crystal_ui::dbus::Urgency::Normal
                        },
                        ..Default::default()
                    };
                    self.apply_notification_events(
                        [crystal_ui::dbus::NotificationEvent::Show(Box::new(
                            incoming,
                        ))],
                        cx,
                    );
                    if let Some(notification) = self
                        .notifications
                        .list
                        .iter_mut()
                        .find(|notification| notification.id == notif_id)
                    {
                        notification.rich.origin = notify::Origin::Portal { app_id, id };
                        notification.rich.default_action = default_action;
                    }
                    // Forget notifications that are gone (dismissed, muted,
                    // or evicted from history), keeping the map within MAX_HISTORY.
                    let notifications = &self.notifications;
                    self.portal_notif_ids
                        .retain(|_, id| notifications.get(*id).is_some());
                }
                portal::PortalEvent::RemoveNotification { app_id, id } => {
                    if let Some(notif_id) = self.portal_notif_ids.remove(&(app_id, id)) {
                        self.apply_notification_events(
                            [crystal_ui::dbus::NotificationEvent::Close { id: notif_id }],
                            cx,
                        );
                    }
                }
                portal::PortalEvent::InhibitChanged(inhibited) => {
                    cx.shell_request(
                        protocol::SHELL_REQ_SET_PORTAL_INHIBIT,
                        vec![WireArg::Uint(u32::from(inhibited))],
                    );
                }
                portal::PortalEvent::RegisterShortcut { id, mods, key } => {
                    cx.shell_request(
                        protocol::SHELL_REQ_REGISTER_SHORTCUT,
                        vec![WireArg::Uint(id), WireArg::Uint(mods), WireArg::Uint(key)],
                    );
                }
                portal::PortalEvent::UnregisterShortcut { id } => {
                    cx.shell_request(
                        protocol::SHELL_REQ_UNREGISTER_SHORTCUT,
                        vec![WireArg::Uint(id)],
                    );
                }
                portal::PortalEvent::ReapChild(child) => {
                    self.track(Ok(child), "portal");
                }
            }
        }
    }
}
