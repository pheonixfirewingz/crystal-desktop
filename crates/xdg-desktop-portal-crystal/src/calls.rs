//! Method calls on the portal object, one function per interface.

use super::*;

pub(crate) fn handle_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    fds: Vec<OwnedFd>,
    look: &PortalLook,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    // Handle Request.Close and Session.Close on dynamic object paths.
    if call.interface == IFACE_REQUEST && call.member == "Close" {
        return close_request(bus, state, call, event_tx, shell_waker);
    }

    if call.interface == IFACE_SESSION && call.member == "Close" {
        return close_session(bus, state, call, event_tx, shell_waker);
    }

    if call.interface == "org.freedesktop.DBus.Peer" && call.member == "Ping" {
        return bus.reply(call, &[]);
    }

    if call.path != PORTAL_PATH {
        return bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "No such object",
        );
    }

    match call.interface.as_str() {
        "org.freedesktop.DBus.Properties" => properties_call(bus, call),
        IFACE_SETTINGS => settings_call(bus, call, look),
        IFACE_FILE_CHOOSER => file_chooser_call(bus, state, call, event_tx, shell_waker),
        IFACE_APP_CHOOSER => app_chooser_call(bus, state, call, event_tx, shell_waker),
        IFACE_OPEN_URI => open_uri_call(bus, call, fds, event_tx, shell_waker),
        IFACE_FILE_MANAGER => file_manager_call(bus, call, event_tx, shell_waker),
        IFACE_NOTIFICATION => notification_call(bus, call, event_tx, shell_waker),
        IFACE_INHIBIT => inhibit_call(bus, state, call, event_tx, shell_waker),
        IFACE_GLOBAL_SHORTCUTS => global_shortcuts_call(bus, state, call, event_tx, shell_waker),
        IFACE_ACCESS => access_call(bus, state, call, event_tx, shell_waker),
        IFACE_BACKGROUND => background_call(bus, state, call, event_tx, shell_waker),
        IFACE_ACCOUNT => account_call(bus, call),
        IFACE_WALLPAPER => wallpaper_call(bus, state, call, event_tx, shell_waker),
        IFACE_PRINT => print_call(bus, state, call, fds),
        IFACE_SECRET => secret_call(bus, state, call, fds),
        IFACE_EMAIL => email_call(bus, call, event_tx, shell_waker),
        IFACE_DYNAMIC_LAUNCHER => dynamic_launcher_call(bus, state, call, event_tx, shell_waker),
        _ => unknown_method(bus, call),
    }
}

/// `Request.Close`: cancels whatever dialog, inhibitor, print job, or
/// keyring read the handle names.
fn close_request(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    let handle = call.path.clone();
    if let Some(pending) = state.pending_file_choosers.remove(&handle) {
        let _ = bus.reply(
            &pending,
            &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
        );
        let _ = event_tx.send(PortalEvent::CloseDialog {
            handle: handle.clone(),
        });
        shell_waker.wake();
    }
    if let Some(pending) = state.pending_app_choosers.remove(&handle) {
        let _ = bus.reply(
            &pending.call,
            &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
        );
        let _ = event_tx.send(PortalEvent::CloseDialog {
            handle: handle.clone(),
        });
        shell_waker.wake();
    }
    if let Some(pending) = state.pending_access.remove(&handle) {
        let _ = bus.reply(
            &pending.call,
            &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
        );
        let _ = event_tx.send(PortalEvent::CloseDialog {
            handle: handle.clone(),
        });
        shell_waker.wake();
    }
    if state.inhibitors.remove(&handle).is_some() {
        if let Ok(mut list) = state.logout_inhibitors.lock() {
            list.retain(|inhibitor| inhibitor.handle != handle);
        }
        state.sync_inhibit(event_tx, shell_waker);
    }
    // A job still reading the document stops; one already queued in
    // CUPS stays there.
    if let Some(pending) = state.pending_prints.remove(&handle) {
        if let Some(cancel) = &pending.cancel {
            cancel.wake();
        }
        let _ = bus.reply(
            &pending.call,
            &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
        );
        let _ = event_tx.send(PortalEvent::CloseDialog {
            handle: handle.clone(),
        });
        shell_waker.wake();
    }
    // The keyring worker dismisses its prompt and ends.
    if let Some(pending) = state.pending_secrets.remove(&handle) {
        pending.cancel.wake();
        let _ = bus.reply(
            &pending.call,
            &[Value::U32(RESPONSE_CANCELLED), Value::properties([])],
        );
    }
    bus.reply(call, &[])
}

/// `Session.Close`: drops a GlobalShortcuts session and its shortcuts.
fn close_session(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    let session_handle = call.path.clone();
    if let Some(session) = state.shortcut_sessions.remove(&session_handle) {
        for (_, _, comp_id) in session.shortcuts {
            state.shortcut_lookup.remove(&comp_id);
            let _ = event_tx.send(PortalEvent::UnregisterShortcut { id: comp_id });
        }
        shell_waker.wake();
    }
    let _ = bus.signal(&session_handle, IFACE_SESSION, "Closed", &[]);
    bus.reply(call, &[])
}

/// Properties: `Get` and `GetAll` on the portal object.
fn properties_call(bus: &mut Bus, call: &Message) -> io::Result<()> {
    match call.member.as_str() {
        "Get" => {
            let iface = call.args.first().and_then(Value::as_str).unwrap_or("");
            let prop = call.args.get(1).and_then(Value::as_str).unwrap_or("");
            match portal_property(iface, prop) {
                Some(val) => bus.reply(call, &[Value::variant(val)]),
                None => bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.UnknownProperty",
                    "Unknown property",
                ),
            }
        }
        "GetAll" => {
            let iface = call.args.first().and_then(Value::as_str).unwrap_or("");
            let props = portal_all_properties(iface);
            bus.reply(call, &[Value::properties(props)])
        }
        _ => unknown_method(bus, call),
    }
}

/// Settings: the appearance and interface keys.
fn settings_call(bus: &mut Bus, call: &Message, look: &PortalLook) -> io::Result<()> {
    match call.member.as_str() {
        "ReadAll" => {
            let namespaces: Vec<String> = call
                .args
                .first()
                .map(|list| {
                    list.items()
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let mut entries = Vec::new();
            for namespace in [APPEARANCE, INTERFACE] {
                if wants(&namespaces, namespace) {
                    let values: Vec<_> = look
                        .settings()
                        .into_iter()
                        .filter(|(group, ..)| *group == namespace)
                        .map(|(_, key, value)| (key, value))
                        .collect();
                    entries.push((Value::str(namespace), Value::properties(values)));
                }
            }
            bus.reply(
                call,
                &[Value::Dict {
                    key: "s".into(),
                    value: "a{sv}".into(),
                    entries,
                }],
            )
        }
        "Read" | "ReadOne" => {
            let namespace = call.args.first().and_then(Value::as_str).unwrap_or("");
            let key = call.args.get(1).and_then(Value::as_str).unwrap_or("");
            match look
                .settings()
                .into_iter()
                .find(|(group, name, _)| namespace == *group && *name == key)
            {
                Some((.., value)) => {
                    let wrapped = if call.member == "ReadOne" {
                        Value::variant(value)
                    } else {
                        // Read returns a variant wrapping the value (spec: v).
                        Value::variant(value)
                    };
                    bus.reply(call, &[wrapped])
                }
                None => bus.reply_error(
                    call,
                    "org.freedesktop.portal.Error.NotFound",
                    "Requested setting not found",
                ),
            }
        }
        _ => unknown_method(bus, call),
    }
}

/// FileChooser: hands the dialog to the shell; the reply waits for it.
fn file_chooser_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "OpenFile" | "SaveFile" | "SaveFiles" => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = call
                .args
                .get(3)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(match call.member.as_str() {
                    "SaveFile" | "SaveFiles" => "Save File",
                    _ => "Open File",
                })
                .to_owned();
            let options = call.args.get(4);
            if state.pending_file_choosers.len() >= MAX_PENDING_FILE_CHOOSERS
                || state.pending_file_choosers.contains_key(&handle)
            {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            let req = build_file_chooser_request(&call.member, handle.clone(), title, options);
            state.pending_file_choosers.insert(handle, call.clone());
            let _ = event_tx.send(PortalEvent::OpenFileChooser(req));
            shell_waker.wake();
            Ok(())
        }
        _ => unknown_method(bus, call),
    }
}

/// AppChooser: the "Open with" dialog and its live choice list.
fn app_chooser_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "ChooseApplication" => {
            let handle = arg_str(call, 0);
            let app_id = arg_str(call, 1);
            let choices = call
                .args
                .get(3)
                .map(extract_string_list)
                .unwrap_or_default();
            let options = call.args.get(4);
            if handle.is_empty()
                || state.pending_app_choosers.len() >= MAX_PENDING_APP_CHOOSERS
                || state.pending_app_choosers.contains_key(&handle)
            {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            let activation_token = options
                .and_then(|o| o.get("activation_token"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let req = build_app_chooser_request(handle.clone(), app_id, choices, options);
            state.pending_app_choosers.insert(
                handle,
                PendingAppChooser {
                    call: call.clone(),
                    activation_token,
                },
            );
            let _ = event_tx.send(PortalEvent::OpenAppChooser(req));
            shell_waker.wake();
            Ok(())
        }
        "UpdateChoices" => {
            let handle = arg_str(call, 0);
            let choices = call
                .args
                .get(1)
                .map(extract_string_list)
                .unwrap_or_default();
            if state.pending_app_choosers.contains_key(&handle) {
                let _ = event_tx.send(PortalEvent::UpdateAppChooser { handle, choices });
                shell_waker.wake();
            }
            bus.reply(call, &[])
        }
        _ => unknown_method(bus, call),
    }
}

/// OpenURI: links, files, and folders.
fn open_uri_call(
    bus: &mut Bus,
    call: &Message,
    fds: Vec<OwnedFd>,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "OpenURI" => {
            let uri = call.args.get(3).and_then(Value::as_str).unwrap_or("");
            let code = if open_uri_target(uri, false, event_tx, shell_waker) {
                RESPONSE_OK
            } else {
                RESPONSE_OTHER
            };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
        }
        "OpenFile" | "OpenDirectory" => {
            let open_dir = call.member == "OpenDirectory";
            let fd_idx = call
                .args
                .get(3)
                .and_then(|v| match v {
                    Value::Fd(i) => Some(*i as usize),
                    _ => None,
                })
                .unwrap_or(0);
            let ok = fds
                .get(fd_idx)
                .and_then(|fd| crystal_sys::fs::fd_path(fd.as_fd()).ok())
                .is_some_and(|path| open_path_target(&path, open_dir, event_tx, shell_waker));
            let code = if ok { RESPONSE_OK } else { RESPONSE_OTHER };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
        }
        _ => unknown_method(bus, call),
    }
}

/// `org.freedesktop.FileManager1`: shows folders and items in Lattice.
fn file_manager_call(
    bus: &mut Bus,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "ShowFolders" | "ShowItems" | "ShowItemProperties" => {
            const MAX_URIS: usize = 4;
            let uris = call.args.first().map(Value::items).unwrap_or(&[]);
            let mut opened = false;
            for uri in uris.iter().filter_map(Value::as_str).take(MAX_URIS) {
                opened |= show_in_lattice(uri, event_tx, shell_waker);
            }
            if opened || uris.is_empty() {
                bus.reply(call, &[])
            } else {
                bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.Failed",
                    "Could not open folder in Lattice",
                )
            }
        }
        _ => unknown_method(bus, call),
    }
}

/// Notification: banners from sandboxed apps.
fn notification_call(
    bus: &mut Bus,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "AddNotification" => {
            let app_id = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let dict = call.args.get(2);
            let title = dict
                .and_then(|d| d.get("title"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let body = dict
                .and_then(|d| d.get("body"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let buttons = dict
                .and_then(|d| d.get("buttons"))
                .map(|list| {
                    list.items()
                        .iter()
                        .filter_map(|button| {
                            let label = button.get("label")?.as_str()?;
                            let action = button.get("action")?.as_str()?;
                            Some((action.to_owned(), label.to_owned()))
                        })
                        .take(MAX_NOTIFICATION_BUTTONS)
                        .collect()
                })
                .unwrap_or_default();
            let default_action = dict
                .and_then(|d| d.get("default-action"))
                .and_then(Value::as_str)
                .filter(|action| !action.is_empty())
                .map(str::to_owned);
            let critical =
                dict.and_then(|d| d.get("priority")).and_then(Value::as_str) == Some("urgent");
            let _ = event_tx.send(PortalEvent::AddNotification {
                app_id,
                id,
                title,
                body,
                buttons,
                default_action,
                critical,
            });
            shell_waker.wake();
            bus.reply(call, &[])
        }
        "RemoveNotification" => {
            let app_id = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let _ = event_tx.send(PortalEvent::RemoveNotification { app_id, id });
            shell_waker.wake();
            bus.reply(call, &[])
        }
        _ => unknown_method(bus, call),
    }
}

/// Inhibit: idle, suspend, and logout inhibitors.
fn inhibit_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "Inhibit" => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let flags = call.args.get(3).and_then(Value::as_u32).unwrap_or(0);
            if !handle.is_empty() {
                if state.inhibitors.len() >= MAX_INHIBITORS
                    && !state.inhibitors.contains_key(&handle)
                {
                    return bus.reply_error(
                        call,
                        "org.freedesktop.portal.Error.Failed",
                        "Too many active inhibitors",
                    );
                }
                if state.inhibitors.remove(&handle).is_some()
                    && let Ok(mut list) = state.logout_inhibitors.lock()
                {
                    list.retain(|inhibitor| inhibitor.handle != handle);
                }
                if flags & INHIBIT_LOGOUT != 0
                    && let Ok(mut list) = state.logout_inhibitors.lock()
                    && list.len() < MAX_LOGOUT_INHIBITORS
                {
                    list.push(LogoutInhibitor {
                        handle: handle.clone(),
                        app_id: arg_str(call, 1).chars().take(64).collect(),
                        reason: call
                            .args
                            .get(4)
                            .and_then(|o| o.get("reason"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .chars()
                            .take(120)
                            .collect(),
                    });
                }
                state.inhibitors.insert(handle, InhibitorEntry { flags });
                state.sync_inhibit(event_tx, shell_waker);
            }
            bus.reply(call, &[])
        }
        "CreateMonitor" => bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])]),
        "QueryEndResponse" => bus.reply(call, &[]),
        _ => unknown_method(bus, call),
    }
}

/// GlobalShortcuts: sessions and shortcuts the user allows.
fn global_shortcuts_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "CreateSession" => {
            let session_handle = arg_str(call, 1);
            if !state.shortcut_sessions.contains_key(&session_handle) {
                if state.shortcut_sessions.len() >= MAX_SHORTCUT_SESSIONS {
                    return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
                }
                state.shortcut_sessions.insert(
                    session_handle,
                    ShortcutSession {
                        app_id: arg_str(call, 2),
                        shortcuts: Vec::new(),
                    },
                );
            }
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }
        "BindShortcuts" => {
            // Nothing is bound until the user allows it: a global shortcut
            // takes its key from every window. Triggers without Ctrl, Alt,
            // or Super are refused (`parse_shortcut_trigger`), so no app can
            // take plain typing.
            let handle = arg_str(call, 0);
            let session_handle = arg_str(call, 1);
            if !state.shortcut_sessions.contains_key(&session_handle) {
                if state.shortcut_sessions.len() >= MAX_SHORTCUT_SESSIONS {
                    return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
                }
                state.shortcut_sessions.insert(
                    session_handle.clone(),
                    ShortcutSession {
                        app_id: String::new(),
                        shortcuts: Vec::new(),
                    },
                );
            }
            let requested = requested_shortcuts(call.args.get(2));
            if requested.is_empty() {
                let results =
                    bind_shortcuts(state, &session_handle, requested, event_tx, shell_waker)
                        .unwrap_or_else(|| Value::properties([]));
                return bus.reply(call, &[Value::U32(RESPONSE_OK), results]);
            }
            let app = state
                .shortcut_sessions
                .get(&session_handle)
                .map(|session| session.app_id.as_str())
                .filter(|app| !app.is_empty())
                .unwrap_or("An app")
                .to_owned();
            let body = requested
                .iter()
                .map(|shortcut| {
                    let description = if shortcut.description.is_empty() {
                        shortcut.id.as_str()
                    } else {
                        shortcut.description.as_str()
                    };
                    format!("{}: {description}", shortcut.trigger)
                })
                .collect::<Vec<_>>()
                .join("\n");
            queue_access(
                bus,
                state,
                call,
                AccessRequest {
                    handle,
                    title: "Allow keyboard shortcuts?".into(),
                    subtitle: format!(
                        "{app} wants these keys in every window. It is told when you press them."
                    ),
                    body,
                    grant_label: "Allow".into(),
                    deny_label: "Don't allow".into(),
                },
                AccessAction::BindShortcuts {
                    session: session_handle,
                    shortcuts: requested,
                },
                event_tx,
                shell_waker,
            );
            Ok(())
        }
        "ListShortcuts" => {
            let session_handle = call.args.get(1).and_then(Value::as_str).unwrap_or("");
            let items: Vec<Value> = state
                .shortcut_sessions
                .get(session_handle)
                .map(|session| {
                    session
                        .shortcuts
                        .iter()
                        .map(|(sid, desc, _)| {
                            Value::Struct(vec![
                                Value::str(sid.clone()),
                                Value::properties([("description", Value::str(desc.clone()))]),
                            ])
                        })
                        .collect()
                })
                .unwrap_or_default();
            let results = Value::properties([(
                "shortcuts",
                Value::Array {
                    item: "(sa{sv})".into(),
                    items,
                },
            )]);
            bus.reply(call, &[Value::U32(RESPONSE_OK), results])
        }
        _ => unknown_method(bus, call),
    }
}

/// Access: the generic permission dialog.
fn access_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "AccessDialog" => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = call
                .args
                .get(3)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Permission Request")
                .to_owned();
            let subtitle = call
                .args
                .get(4)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let body = call
                .args
                .get(5)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let options = call.args.get(6);
            let grant_label = options
                .and_then(|o| o.get("grant_label"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Allow")
                .to_owned();
            let deny_label = options
                .and_then(|o| o.get("deny_label"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Deny")
                .to_owned();
            queue_access(
                bus,
                state,
                call,
                AccessRequest {
                    handle,
                    title,
                    subtitle,
                    body,
                    grant_label,
                    deny_label,
                },
                AccessAction::Empty,
                event_tx,
                shell_waker,
            );
            Ok(())
        }
        _ => unknown_method(bus, call),
    }
}

/// Background: app states, background notices, autostart.
fn background_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "GetAppState" => bus.reply(call, &[app_states_value(&state.app_states)]),
        "NotifyBackground" => {
            let app_id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let name = call
                .args
                .get(2)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&app_id)
                .to_owned();
            let _ = event_tx.send(PortalEvent::AddNotification {
                app_id: app_id.clone(),
                id: format!("bg-{app_id}"),
                title: format!("{name} is running in the background"),
                body: "Manage background permissions in Refract › Privacy & Security.".into(),
                buttons: Vec::new(),
                default_action: None,
                critical: false,
            });
            shell_waker.wake();
            bus.reply(
                call,
                &[
                    Value::U32(RESPONSE_OK),
                    Value::properties([("result", Value::U32(2))]),
                ],
            )
        }
        "EnableAutostart" => {
            // `xdg-desktop-portal` writes and removes autostart entries
            // itself (with the `flatpak run` wrapper) and never calls this.
            // Writing an app's command line verbatim would let a sandboxed
            // app run anything at login, so nothing is written: the answer
            // is always "not enabled".
            bus.reply(call, &[Value::Bool(false)])
        }
        _ => unknown_method(bus, call),
    }
}

/// Account: the current user's name and picture.
fn account_call(bus: &mut Bus, call: &Message) -> io::Result<()> {
    match call.member.as_str() {
        "GetUserInformation" => {
            let (id, name, image) = current_user_info();
            let mut props = vec![("id", Value::str(id)), ("name", Value::str(name))];
            if let Some(uri) = image {
                props.push(("image", Value::str(uri)));
            }
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties(props)])
        }
        _ => unknown_method(bus, call),
    }
}

/// Wallpaper: sets the desktop wallpaper, with a preview when asked.
fn wallpaper_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "SetWallpaperURI" => {
            let uri = call.args.get(3).and_then(Value::as_str).unwrap_or("");
            let options = call.args.get(4);
            let show_preview = options
                .and_then(|o| o.get("show-preview"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let set_on = options
                .and_then(|o| o.get("set-on"))
                .and_then(Value::as_str)
                .unwrap_or("both");
            let path = file_uri_to_path(uri).filter(|p| p.is_file());
            // The lock screen always shows the desktop's wallpaper, so a
            // lock-screen-only wallpaper cannot be set.
            let Some(path) = path.filter(|_| wallpaper_target_supported(set_on)) else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            if show_preview {
                let request = wallpaper_request(arg_str(call, 0), &arg_str(call, 1), &path);
                queue_access(
                    bus,
                    state,
                    call,
                    request,
                    AccessAction::Wallpaper(path),
                    event_tx,
                    shell_waker,
                );
                return Ok(());
            }
            let _ = event_tx.send(PortalEvent::SetWallpaper(path));
            shell_waker.wake();
            bus.reply(call, &[Value::U32(RESPONSE_OK), Value::properties([])])
        }
        _ => unknown_method(bus, call),
    }
}

/// Print: the print dialog and CUPS jobs.
fn print_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    fds: Vec<OwnedFd>,
) -> io::Result<()> {
    match call.member.as_str() {
        "PreparePrint" => {
            let settings = PrintSettings::from_portal(call.args.get(4), call.args.get(5));
            start_print(state, bus, call, None, settings);
            Ok(())
        }
        "Print" => {
            let document = match call.args.get(4) {
                Some(Value::Fd(index)) => fds.into_iter().nth(*index as usize),
                _ => None,
            };
            let Some(document) = document else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            let token = call
                .args
                .get(5)
                .and_then(|options| options.get("token"))
                .and_then(Value::as_u32);
            let app_id = arg_str(call, 1);
            let prepared = token.and_then(|token| {
                let index = state
                    .print_tokens
                    .iter()
                    .position(|(t, app, _)| *t == token && *app == app_id)?;
                state
                    .print_tokens
                    .remove(index)
                    .map(|(_, _, settings)| settings)
            });
            match prepared {
                Some(settings) => {
                    let pending = PendingPrint {
                        call: call.clone(),
                        title: arg_str(call, 3),
                        app_id: arg_str(call, 1),
                        document: Some(document),
                        settings,
                        cancel: None,
                    };
                    send_print_job(state, bus, arg_str(call, 0), pending);
                }
                None => {
                    start_print(
                        state,
                        bus,
                        call,
                        Some(document),
                        PrintSettings::from_portal(None, None),
                    );
                }
            }
            Ok(())
        }
        _ => unknown_method(bus, call),
    }
}

/// Secret: one keyring key per sandboxed app, read on a worker.
fn secret_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    fds: Vec<OwnedFd>,
) -> io::Result<()> {
    match call.member.as_str() {
        "RetrieveSecret" => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            // Host apps reach the keyring directly; only sandboxed apps,
            // which the frontend names, get a portal key.
            let app_id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let fd = match call.args.get(2) {
                Some(Value::Fd(index)) => fds.into_iter().nth(*index as usize),
                _ => None,
            };
            let (Some(fd), false) = (fd, app_id.is_empty()) else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            if state.pending_secrets.contains_key(&handle) {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            let (Some(slot), Ok(cancel)) = (
                state.secret_workers.start(MAX_PENDING_SECRETS),
                Waker::new().map(Arc::new),
            ) else {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            };
            let tx = state.worker_tx.clone();
            let waker = Arc::clone(&state.portal_waker);
            let worker_handle = handle.clone();
            let worker_cancel = Arc::clone(&cancel);
            let spawned = std::thread::Builder::new()
                .name("portal-secret".into())
                .spawn(move || {
                    let _slot = slot;
                    let outcome = crate::keyring::retrieve(&app_id, fd, &worker_cancel);
                    let _ = tx.send(PortalCommand::SecretDone {
                        handle: worker_handle,
                        outcome,
                    });
                    waker.wake();
                });
            if spawned.is_err() {
                return bus.reply(call, &[Value::U32(RESPONSE_OTHER), Value::properties([])]);
            }
            state.pending_secrets.insert(
                handle,
                PendingSecret {
                    call: call.clone(),
                    cancel,
                },
            );
            Ok(())
        }
        _ => unknown_method(bus, call),
    }
}

/// Email: composes through the `mailto:` handler.
fn email_call(
    bus: &mut Bus,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "ComposeEmail" => {
            let options = call.args.get(3);
            let mailto = build_mailto_uri(options);
            let code = if spawn_detached("xdg-open", &[&mailto], event_tx, shell_waker) {
                RESPONSE_OK
            } else {
                RESPONSE_OTHER
            };
            bus.reply(call, &[Value::U32(code), Value::properties([])])
        }
        _ => unknown_method(bus, call),
    }
}

/// DynamicLauncher: launchers an app adds to Start, after the user agrees.
fn dynamic_launcher_call(
    bus: &mut Bus,
    state: &mut PortalState,
    call: &Message,
    event_tx: &Sender<PortalEvent>,
    shell_waker: &Waker,
) -> io::Result<()> {
    match call.member.as_str() {
        "PrepareInstall" => {
            let handle = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let app_id = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("An application");
            let name = call
                .args
                .get(3)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(app_id)
                .to_owned();
            let token = format!("crystal-launcher-{}", state.next_launcher_token);
            state.next_launcher_token = state.next_launcher_token.wrapping_add(1).max(1);
            queue_access(
                bus,
                state,
                call,
                AccessRequest {
                    handle,
                    title: "Create App Launcher".into(),
                    subtitle: format!("Add “{name}” to Start?"),
                    body: format!("Requested by {app_id}."),
                    grant_label: "Create".into(),
                    deny_label: "Cancel".into(),
                },
                AccessAction::DynamicLauncher { name, token },
                event_tx,
                shell_waker,
            );
            Ok(())
        }
        "RequestInstallToken" => {
            let token = format!("crystal-launcher-{}", state.next_launcher_token);
            state.next_launcher_token = state.next_launcher_token.wrapping_add(1).max(1);
            bus.reply(call, &[Value::str(token)])
        }
        _ => unknown_method(bus, call),
    }
}

fn unknown_method(bus: &mut Bus, call: &Message) -> io::Result<()> {
    bus.reply_error(
        call,
        "org.freedesktop.DBus.Error.UnknownMethod",
        "Unknown method",
    )
}
