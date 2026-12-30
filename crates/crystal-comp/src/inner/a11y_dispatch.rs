//! Accessibility provider/consumer Wayland dispatch and event delivery.

use super::agent_input::{self, AgentInput};
use super::{
    A11yHub, ClientContext, Object, SHELL_CLIENT, SurfaceSnapshot, protocol, protocol_error,
};
use crate::a11y::{self, ConsumerKind};
use crate::sync::Locked;
use crystal_sys::fd::AsFd;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// Runs `f` on the accessibility broker, then wakes the client threads it
/// queued work for (after the lock is released).
pub(super) fn with_a11y<R>(
    context: &ClientContext<'_>,
    f: impl FnOnce(&mut A11yHub, u64) -> R,
) -> R {
    let (result, wake) = {
        let mut hub = context.a11y.hub.locked();
        let result = f(&mut hub, context.client_id);
        (result, hub.take_wake())
    };
    for client in wake {
        context.bell.ring(client);
    }
    result
}

/// Like [`with_a11y`] for work that checks policy against the surface list
/// (lock order: surfaces, then the broker).
pub(super) fn with_a11y_surfaces<R>(
    context: &ClientContext<'_>,
    f: impl FnOnce(&mut A11yHub, u64, &[SurfaceSnapshot]) -> R,
) -> R {
    let (result, wake) = {
        let surfaces = context.shared.locked();
        let mut hub = context.a11y.hub.locked();
        let result = f(&mut hub, context.client_id, &surfaces);
        (result, hub.take_wake())
    };
    for client in wake {
        context.bell.ring(client);
    }
    result
}

/// An accessibility protocol error on `object`; the request loop sends it as
/// `wl_display.error` before closing the connection.
fn a11y_error(object: u32, code: u32, message: &str) -> io::Error {
    super::object_error(object, code, message)
}

/// `crystal_a11y_provider_v1` requests. Everything here is untrusted.
pub(super) fn dispatch_a11y_provider(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match message.opcode {
        PROVIDER_REQ_DESTROY => {
            objects.remove(&id);
            connection.unregister_interface(id);
            with_a11y(context, super::a11y::A11yHub::provider_destroyed);
        }
        PROVIDER_REQ_SNAPSHOT => {
            let serial = reader.uint()?;
            let size = reader.uint()?;
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("a11y snapshot missing fd"))?;
            let answer = with_a11y(context, |hub, client| {
                hub.take_answer(client, serial, a11y::Op::Snapshot)
            });
            let pending = match answer {
                a11y::Answer::Pending(pending) => pending,
                a11y::Answer::Expired => return Ok(()),
                a11y::Answer::Bad => {
                    return Err(a11y_error(
                        id,
                        PROVIDER_ERROR_BAD_SERIAL,
                        "a11y snapshot for a serial that is not pending",
                    ));
                }
            };
            // Synchronous and bounded: sealed memory, at most 1 MiB, read
            // with positioned I/O on this client's own thread.
            let file = File::from(fd);
            let rebuilt = a11y::rebuild(&file, size, pending.kind);
            drop(file);
            let error = match &rebuilt {
                Err(a11y::RebuildError::Unsealed) => {
                    Some((PROVIDER_ERROR_UNSEALED, "a11y snapshot memfd is not sealed"))
                }
                Err(a11y::RebuildError::TooLarge) => {
                    Some((PROVIDER_ERROR_TOO_LARGE, "a11y snapshot too large"))
                }
                _ => None,
            };
            with_a11y_surfaces(context, |hub, _, surfaces| {
                hub.deliver_snapshot(&pending, rebuilt, surfaces);
            });
            if let Some((code, text)) = error {
                return Err(a11y_error(id, code, text));
            }
        }
        PROVIDER_REQ_CHANGED => {
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("a11y changed names no wl_surface"));
            }
            let count = context.a11y.changed.entry(surface).or_insert(0);
            *count += 1;
            if *count > a11y::FLOOD_LIMIT {
                return Err(a11y_error(
                    id,
                    PROVIDER_ERROR_FLOOD,
                    "a11y changed sent faster than the surface commits",
                ));
            }
            // Only the first per commit reaches consumers, and at most one
            // per window per CHANGE_INTERVAL; the rest are ignored until the
            // flood limit.
            if *count == 1 {
                let now = Instant::now();
                if with_a11y(context, |hub, client| {
                    hub.provider_changed(client, surface, now)
                }) {
                    context.a11y.changes_held = true;
                }
            }
        }
        PROVIDER_REQ_SET_PRIVATE => {
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("a11y set_private names no wl_surface"));
            }
            with_a11y(context, |hub, client| {
                hub.provider_set_private(client, surface);
            });
        }
        PROVIDER_REQ_PERFORMED => {
            let serial = reader.uint()?;
            let result = reader.uint()?;
            let answer = with_a11y(context, |hub, client| {
                hub.take_answer(client, serial, a11y::Op::Perform)
            });
            match answer {
                a11y::Answer::Pending(pending) => {
                    with_a11y_surfaces(context, |hub, _, surfaces| {
                        hub.deliver_performed(&pending, result, surfaces);
                    });
                }
                a11y::Answer::Expired => {}
                a11y::Answer::Bad => {
                    return Err(a11y_error(
                        id,
                        PROVIDER_ERROR_BAD_SERIAL,
                        "a11y performed for a serial that is not pending",
                    ));
                }
            }
        }
        _ => return Err(protocol_error("invalid crystal_a11y_provider_v1 opcode")),
    }
    Ok(())
}

/// `crystal_a11y_bridge_v1` requests (only on the `crystal-atspi`
/// connection). The bridge is trusted to describe apps, not to see more
/// than consumers may: every snapshot is rebuilt and checked here exactly
/// like an app's.
pub(super) fn dispatch_a11y_bridge(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    let bad_serial = || {
        a11y_error(
            id,
            BRIDGE_ERROR_BAD_SERIAL,
            "a11y bridge answer for a serial that is not pending",
        )
    };
    match message.opcode {
        BRIDGE_REQ_DESTROY => {
            objects.remove(&id);
            connection.unregister_interface(id);
            with_a11y(context, super::a11y::A11yHub::bridge_detached);
        }
        BRIDGE_REQ_SNAPSHOT => {
            let serial = reader.uint()?;
            let size = reader.uint()?;
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("a11y bridge snapshot missing fd"))?;
            let answer = with_a11y(context, |hub, client| {
                hub.take_answer(client, serial, a11y::Op::Snapshot)
            });
            let pending = match answer {
                a11y::Answer::Pending(pending) => pending,
                a11y::Answer::Expired => return Ok(()),
                a11y::Answer::Bad => return Err(bad_serial()),
            };
            let file = File::from(fd);
            let rebuilt = a11y::rebuild(&file, size, pending.kind);
            drop(file);
            let error = match &rebuilt {
                Err(a11y::RebuildError::Unsealed) => Some((
                    BRIDGE_ERROR_UNSEALED,
                    "a11y bridge snapshot memfd is not sealed",
                )),
                Err(a11y::RebuildError::TooLarge) => {
                    Some((BRIDGE_ERROR_TOO_LARGE, "a11y bridge snapshot too large"))
                }
                _ => None,
            };
            with_a11y_surfaces(context, |hub, _, surfaces| {
                hub.deliver_snapshot(&pending, rebuilt, surfaces);
            });
            if let Some((code, text)) = error {
                return Err(a11y_error(id, code, text));
            }
        }
        BRIDGE_REQ_CHANGED => {
            let lo = reader.uint()?;
            let hi = reader.uint()?;
            with_a11y(context, |hub, client| {
                hub.bridge_changed(client, join(lo, hi))
            });
        }
        BRIDGE_REQ_PERFORMED => {
            let serial = reader.uint()?;
            let result = reader.uint()?;
            let answer = with_a11y(context, |hub, client| {
                hub.take_answer(client, serial, a11y::Op::Perform)
            });
            match answer {
                a11y::Answer::Pending(pending) => {
                    with_a11y_surfaces(context, |hub, _, surfaces| {
                        hub.deliver_performed(&pending, result, surfaces);
                    });
                }
                a11y::Answer::Expired => {}
                a11y::Answer::Bad => return Err(bad_serial()),
            }
        }
        BRIDGE_REQ_NO_TREE => {
            let serial = reader.uint()?;
            if !with_a11y_surfaces(context, |hub, client, surfaces| {
                hub.bridge_no_tree(client, serial, surfaces)
            }) {
                return Err(bad_serial());
            }
        }
        _ => return Err(protocol_error("invalid crystal_a11y_bridge_v1 opcode")),
    }
    Ok(())
}

/// The bridge's send step: the bus socket once, `enabled`, the window
/// list, subscriptions, then requests.
fn send_bridge_state(
    connection: &mut Connection,
    bridge: u32,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    if !context.a11y.bridge_bus_sent {
        context.a11y.bridge_bus_sent = true;
        if let Some(socket) = context.a11y.hub.locked().bridge_bus_socket() {
            connection.send_fd(
                bridge,
                BRIDGE_EVT_BUS_SOCKET,
                Arguments::new(),
                socket.as_fd(),
            )?;
        }
    }
    let (enabled, windows, (subscriptions, events)) = {
        let surfaces = context.shared.locked();
        let focus = context.input.locked().keyboard_focus;
        let mut hub = context.a11y.hub.locked();
        let enabled = hub.bridge_enabled();
        let windows = hub.bridge_windows(&surfaces, focus);
        let taken = hub.take_bridge_events(context.client_id);
        let wake = hub.take_wake();
        drop(hub);
        drop(surfaces);
        for client in wake {
            context.bell.ring(client);
        }
        (enabled, windows, taken)
    };
    if context.a11y.bridge_enabled_sent != Some(enabled) {
        context.a11y.bridge_enabled_sent = Some(enabled);
        connection.send(
            bridge,
            BRIDGE_EVT_ENABLED,
            Arguments::new().uint(u32::from(enabled)),
        )?;
    }
    let mut gone: Vec<u64> = context
        .a11y
        .bridge_windows_sent
        .keys()
        .filter(|id| !windows.iter().any(|window| window.id == **id))
        .copied()
        .collect();
    gone.sort_unstable();
    for window in gone {
        context.a11y.bridge_windows_sent.remove(&window);
        let (lo, hi) = split(window);
        connection.send(
            bridge,
            BRIDGE_EVT_WINDOW_REMOVED,
            Arguments::new().uint(lo).uint(hi),
        )?;
    }
    for window in windows {
        if context.a11y.bridge_windows_sent.get(&window.id) == Some(&window) {
            continue;
        }
        let (lo, hi) = split(window.id);
        connection.send(
            bridge,
            BRIDGE_EVT_WINDOW,
            Arguments::new()
                .uint(lo)
                .uint(hi)
                .uint(window.pid)
                .string(&window.app_id)
                .string(&window.title)
                .uint(u32::from(window.focused))
                .int(window.origin.0)
                .int(window.origin.1)
                .uint(window.size.0)
                .uint(window.size.1),
        )?;
        context.a11y.bridge_windows_sent.insert(window.id, window);
    }
    for (window, on) in subscriptions {
        let (lo, hi) = split(window);
        connection.send(
            bridge,
            BRIDGE_EVT_SUBSCRIBE,
            Arguments::new().uint(lo).uint(hi).uint(u32::from(on)),
        )?;
    }
    for event in events {
        match event {
            a11y::BridgeEvent::SnapshotRequest { serial, window } => {
                let (lo, hi) = split(window);
                connection.send(
                    bridge,
                    BRIDGE_EVT_SNAPSHOT_REQUEST,
                    Arguments::new().uint(serial).uint(lo).uint(hi),
                )?;
            }
            a11y::BridgeEvent::Perform {
                serial,
                window,
                node,
                generation,
                action,
                value,
            } => {
                let (window_lo, window_hi) = split(window);
                let (node_lo, node_hi) = split(node);
                let (generation_lo, generation_hi) = split(generation);
                connection.send(
                    bridge,
                    BRIDGE_EVT_PERFORM,
                    Arguments::new()
                        .uint(serial)
                        .uint(window_lo)
                        .uint(window_hi)
                        .uint(node_lo)
                        .uint(node_hi)
                        .uint(generation_lo)
                        .uint(generation_hi)
                        .uint(action)
                        .string(&value),
                )?;
            }
        }
    }
    Ok(())
}

/// `crystal_a11y_consumer_v1` requests (only on consumer connections).
pub(super) fn dispatch_a11y_consumer(
    message: &Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    let id = message.sender_id;
    let kind = context
        .a11y
        .kind
        .ok_or_else(|| protocol_error("a11y consumer on a non-consumer connection"))?;
    let mut reader = Reader::new(&message.body);
    if message.opcode == CONSUMER_REQ_HELLO {
        let claimed = reader.uint()?;
        if context.a11y.hello {
            return Err(a11y_error(id, CONSUMER_ERROR_NO_HELLO, "second a11y hello"));
        }
        if ConsumerKind::from_wire(claimed) != Some(kind) {
            return Err(a11y_error(
                id,
                CONSUMER_ERROR_KIND_MISMATCH,
                "a11y hello names another consumer kind",
            ));
        }
        context.a11y.hello = true;
        with_a11y(context, super::a11y::A11yHub::consumer_hello);
        return Ok(());
    }
    if !context.a11y.hello {
        return Err(a11y_error(
            id,
            CONSUMER_ERROR_NO_HELLO,
            "a11y request before hello",
        ));
    }
    let now = Instant::now();
    let window = |reader: &mut Reader| -> io::Result<u64> {
        Ok(a11y::wire::join(reader.uint()?, reader.uint()?))
    };
    match message.opcode {
        CONSUMER_REQ_SUBSCRIBE => {
            let window = window(&mut reader)?;
            let on = reader.uint()? != 0;
            with_a11y_surfaces(context, |hub, client, surfaces| {
                hub.consumer_subscribe(client, window, on, surfaces, now);
            });
        }
        CONSUMER_REQ_SNAPSHOT => {
            let serial = reader.uint()?;
            let window = window(&mut reader)?;
            with_a11y_surfaces(context, |hub, client, surfaces| {
                hub.consumer_snapshot(client, serial, window, surfaces, now);
            });
        }
        CONSUMER_REQ_PERFORM => {
            let serial = reader.uint()?;
            let window = window(&mut reader)?;
            let node = a11y::wire::join(reader.uint()?, reader.uint()?);
            let generation = a11y::wire::join(reader.uint()?, reader.uint()?);
            let code = reader.uint()?;
            let value = reader.string()?;
            let Some(action) = crystal_wayland::a11y::Action::from_wire(code) else {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_BAD_ACTION,
                    "unknown a11y action",
                ));
            };
            if value.len() > crystal_wayland::a11y::MAX_STRING_BYTES
                || (action != crystal_wayland::a11y::Action::SetValue && !value.is_empty())
            {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_BAD_VALUE,
                    "invalid a11y action value",
                ));
            }
            let request = a11y::PerformRequest {
                node,
                generation,
                action,
                value: value.to_owned(),
            };
            with_a11y_surfaces(context, |hub, client, surfaces| {
                hub.consumer_perform(client, serial, window, request, surfaces, now);
            });
        }
        CONSUMER_REQ_REQUEST_ACCESS => {
            let control = reader.uint()? != 0;
            if let Err(code) = with_a11y(context, |hub, client| {
                hub.consumer_request_access(client, control)
            }) {
                return Err(a11y_error(id, code, "invalid a11y request_access"));
            }
        }
        CONSUMER_REQ_ACTIVATE_WINDOW => {
            let serial = reader.uint()?;
            let window = window(&mut reader)?;
            // Lock order: surfaces, input, then the broker.
            let output = super::unpack_size(context.output_size.load(Ordering::Acquire));
            let mut surfaces = context.shared.locked();
            let mut input = context.input.locked();
            let (outcome, wake) = {
                let mut hub = context.a11y.hub.locked();
                let outcome = match hub.consumer_activate(context.client_id, window, &surfaces, now)
                {
                    Ok(key) => {
                        let index = surfaces
                            .iter()
                            .position(|s| (s.client_id, s.surface_id) == key);
                        match index {
                            Some(index) => {
                                super::sync_surfaces_into_wm(&mut input, &surfaces);
                                super::activate_window(
                                    &mut input,
                                    &mut surfaces,
                                    index,
                                    output,
                                    now,
                                );
                                OUTCOME_OK
                            }
                            None => OUTCOME_UNKNOWN,
                        }
                    }
                    Err(outcome) => outcome,
                };
                hub.consumer_result(context.client_id, serial, outcome);
                (outcome, hub.take_wake())
            };
            drop(input);
            drop(surfaces);
            for client in wake {
                context.bell.ring(client);
            }
            if outcome == OUTCOME_OK {
                context.bell.ring_others(context.client_id);
            }
        }
        CONSUMER_REQ_LAUNCH => {
            let serial = reader.uint()?;
            let app = reader.string()?;
            if app.is_empty() || app.len() > 255 {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_BAD_VALUE,
                    "invalid a11y launch app",
                ));
            }
            let app = app.to_owned();
            with_a11y(context, |hub, client| {
                hub.consumer_launch(client, serial, &app, now);
            });
        }
        CONSUMER_REQ_HIGHLIGHT | CONSUMER_REQ_CURTAIN | CONSUMER_REQ_CAPTURE_KEYS => {
            let reader_kind = with_a11y(context, |hub, client| hub.consumer_kind(client));
            if reader_kind != Some(ConsumerKind::ScreenReader) {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_NOT_READER,
                    "only the screen reader draws or takes keys",
                ));
            }
            match message.opcode {
                CONSUMER_REQ_HIGHLIGHT => {
                    let window = window(&mut reader)?;
                    let x = reader.int()?;
                    let y = reader.int()?;
                    let width = reader.uint()?.min(1 << 15);
                    let height = reader.uint()?.min(1 << 15);
                    let highlight = (window != 0 && width > 0 && height > 0)
                        .then_some((window, (x, y, width, height)));
                    with_a11y(context, |hub, client| {
                        hub.reader_highlight(client, highlight)
                    });
                }
                CONSUMER_REQ_CURTAIN => {
                    let on = reader.uint()? != 0;
                    with_a11y(context, |hub, client| hub.reader_curtain(client, on));
                }
                _ => {
                    let on = reader.uint()? != 0;
                    with_a11y(context, |hub, client| hub.reader_capture_keys(client, on));
                }
            }
            // The compositor's loop draws the overlay and routes keys.
            context.bell.ring_compositor();
        }
        CONSUMER_REQ_PRESS_KEY
        | CONSUMER_REQ_TYPE_TEXT
        | CONSUMER_REQ_POINTER
        | CONSUMER_REQ_SCROLL => {
            let kind = with_a11y(context, |hub, client| hub.consumer_kind(client));
            if kind != Some(ConsumerKind::Agent) {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_NOT_AGENT,
                    "only the AI connection sends input",
                ));
            }
            let serial = reader.uint()?;
            let window = window(&mut reader)?;
            let bad = |what: &str| a11y_error(id, CONSUMER_ERROR_BAD_VALUE, what);
            let input = match message.opcode {
                CONSUMER_REQ_PRESS_KEY => {
                    let modifiers = reader.uint()?;
                    let key = reader.uint()?;
                    if !(1..=MAX_INPUT_KEY).contains(&key)
                        || modifiers & !(MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER | MOD_ALTGR)
                            != 0
                    {
                        return Err(bad("invalid a11y press_key"));
                    }
                    AgentInput::Key { modifiers, key }
                }
                CONSUMER_REQ_TYPE_TEXT => {
                    let text = reader.string()?;
                    if text.is_empty() || text.len() > MAX_TYPED_TEXT || text.contains('\0') {
                        return Err(bad("invalid a11y type_text"));
                    }
                    AgentInput::Text(text.to_owned())
                }
                CONSUMER_REQ_POINTER => {
                    let x = reader.int()?;
                    let y = reader.int()?;
                    let button = reader.uint()?;
                    let clicks = reader.uint()?;
                    if button > 3 || clicks > 3 {
                        return Err(bad("invalid a11y pointer"));
                    }
                    AgentInput::Pointer {
                        x,
                        y,
                        button,
                        clicks,
                    }
                }
                _ => {
                    let x = reader.int()?;
                    let y = reader.int()?;
                    let dx = reader.int()?;
                    let dy = reader.int()?;
                    let range = -MAX_SCROLL_CLICKS..=MAX_SCROLL_CLICKS;
                    if !range.contains(&dx) || !range.contains(&dy) {
                        return Err(bad("invalid a11y scroll"));
                    }
                    AgentInput::Scroll { x, y, dx, dy }
                }
            };
            agent_input(context, serial, window, input, now);
        }
        CONSUMER_REQ_DRAG => {
            let kind = with_a11y(context, |hub, client| hub.consumer_kind(client));
            if kind != Some(ConsumerKind::Agent) {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_NOT_AGENT,
                    "only the AI connection sends input",
                ));
            }
            let serial = reader.uint()?;
            let source = window(&mut reader)?;
            let from = (reader.int()?, reader.int()?);
            let target = window(&mut reader)?;
            let to = (reader.int()?, reader.int()?);
            agent_drag(context, serial, (source, from), (target, to), now);
        }
        CONSUMER_REQ_MANAGE_WINDOW => {
            let kind = with_a11y(context, |hub, client| hub.consumer_kind(client));
            if kind != Some(ConsumerKind::Agent) {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_NOT_AGENT,
                    "only the AI connection manages windows",
                ));
            }
            let serial = reader.uint()?;
            let window = window(&mut reader)?;
            let op = reader.uint()?;
            let arg = reader.uint()?;
            let valid = match op {
                WINDOW_OP_CLOSE | WINDOW_OP_MINIMIZE | WINDOW_OP_MAXIMIZE | WINDOW_OP_RESTORE
                | WINDOW_OP_FULLSCREEN => arg == 0,
                WINDOW_OP_MOVE_TO_WORKSPACE => (1..=MAX_WORKSPACES).contains(&arg),
                _ => false,
            };
            if !valid {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_BAD_VALUE,
                    "invalid a11y manage_window",
                ));
            }
            agent_manage_window(context, serial, window, op, arg, now);
        }
        CONSUMER_REQ_SWITCH_WORKSPACE => {
            let kind = with_a11y(context, |hub, client| hub.consumer_kind(client));
            if kind != Some(ConsumerKind::Agent) {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_NOT_AGENT,
                    "only the AI connection switches workspaces",
                ));
            }
            let serial = reader.uint()?;
            let workspace = reader.uint()?;
            if !(1..=MAX_WORKSPACES).contains(&workspace) {
                return Err(a11y_error(
                    id,
                    CONSUMER_ERROR_BAD_VALUE,
                    "invalid a11y switch_workspace",
                ));
            }
            agent_switch_workspace(context, serial, workspace, now);
        }
        _ => return Err(protocol_error("invalid crystal_a11y_consumer_v1 opcode")),
    }
    Ok(())
}

/// Applies a window-management operation (`manage_window`) to an
/// application window the agent may control.
fn agent_manage_window(
    context: &ClientContext<'_>,
    serial: u32,
    window: u64,
    op: u32,
    arg: u32,
    now: Instant,
) {
    use a11y::wire::*;
    let output = super::unpack_size(context.output_size.load(Ordering::Acquire));
    let mut surfaces = context.shared.locked();
    let mut input = context.input.locked();
    let (outcome, wake) = {
        let mut hub = context.a11y.hub.locked();
        let outcome = if agent_input::busy(&input) {
            OUTCOME_BUSY
        } else {
            match hub.consumer_activate(context.client_id, window, &surfaces, now) {
                Ok(key @ (client, surface)) => {
                    match surfaces
                        .iter()
                        .position(|s| (s.client_id, s.surface_id) == key)
                    {
                        Some(index) => {
                            super::sync_surfaces_into_wm(&mut input, &surfaces);
                            let reserved = (input.reserved_top, input.reserved_bottom);
                            match op {
                                WINDOW_OP_CLOSE => {
                                    super::queue_input(
                                        &mut input,
                                        client,
                                        super::RoutedInput::Close { surface },
                                    );
                                    OUTCOME_OK
                                }
                                WINDOW_OP_MINIMIZE => {
                                    super::minimize_window(
                                        &mut input,
                                        &mut surfaces,
                                        index,
                                        output,
                                        now,
                                    );
                                    OUTCOME_OK
                                }
                                WINDOW_OP_MAXIMIZE => {
                                    if input.wm.is_phone() {
                                        OUTCOME_REFUSED
                                    } else {
                                        surfaces[index].maximized = true;
                                        if let Some(w) = input.wm.window_mut(key) {
                                            w.maximized = true;
                                        }
                                        input.wm.relayout_workspace(
                                            surfaces[index].workspace,
                                            output,
                                            reserved,
                                            now,
                                            false,
                                        );
                                        super::queue_input(
                                            &mut input,
                                            client,
                                            super::RoutedInput::WindowState {
                                                surface,
                                                maximized: Some(true),
                                                fullscreen: None,
                                            },
                                        );
                                        OUTCOME_OK
                                    }
                                }
                                WINDOW_OP_RESTORE => {
                                    if surfaces[index].minimized {
                                        super::activate_window(
                                            &mut input,
                                            &mut surfaces,
                                            index,
                                            output,
                                            now,
                                        );
                                    }
                                    if surfaces[index].maximized || surfaces[index].fullscreen {
                                        surfaces[index].maximized = false;
                                        surfaces[index].fullscreen = false;
                                        if let Some(w) = input.wm.window_mut(key) {
                                            w.maximized = false;
                                            w.fullscreen = false;
                                        }
                                        input.wm.relayout_workspace(
                                            surfaces[index].workspace,
                                            output,
                                            reserved,
                                            now,
                                            false,
                                        );
                                        super::queue_input(
                                            &mut input,
                                            client,
                                            super::RoutedInput::WindowState {
                                                surface,
                                                maximized: Some(false),
                                                fullscreen: Some(false),
                                            },
                                        );
                                    }
                                    OUTCOME_OK
                                }
                                WINDOW_OP_FULLSCREEN => {
                                    surfaces[index].fullscreen = true;
                                    if let Some(w) = input.wm.window_mut(key) {
                                        w.fullscreen = true;
                                    }
                                    input.wm.relayout_workspace(
                                        surfaces[index].workspace,
                                        output,
                                        reserved,
                                        now,
                                        false,
                                    );
                                    super::queue_input(
                                        &mut input,
                                        client,
                                        super::RoutedInput::WindowState {
                                            surface,
                                            maximized: None,
                                            fullscreen: Some(true),
                                        },
                                    );
                                    OUTCOME_OK
                                }
                                WINDOW_OP_MOVE_TO_WORKSPACE => {
                                    let target =
                                        (arg - 1).min(u32::from(crate::wm::MAX_WORKSPACE)) as u8;
                                    if input
                                        .wm
                                        .move_to_workspace(key, target, output, reserved, now)
                                    {
                                        surfaces[index].workspace = target;
                                        if input.keyboard_focus == Some(key)
                                            && target != input.active_workspace
                                        {
                                            let next = input.wm.focused();
                                            super::set_keyboard_focus(&mut input, next);
                                        }
                                        super::sync_wm_to_surfaces_and_configure(
                                            &mut input,
                                            &mut surfaces,
                                        );
                                        OUTCOME_OK
                                    } else {
                                        OUTCOME_REFUSED
                                    }
                                }
                                _ => OUTCOME_REFUSED,
                            }
                        }
                        None => OUTCOME_UNKNOWN,
                    }
                }
                Err(outcome) => outcome,
            }
        };
        hub.consumer_result(context.client_id, serial, outcome);
        (outcome, hub.take_wake())
    };
    drop(input);
    drop(surfaces);
    for client in wake {
        context.bell.ring(client);
    }
    if outcome == OUTCOME_OK {
        context.bell.ring_others(context.client_id);
        context.bell.ring_compositor();
    }
}

/// Switches to the 1-based `workspace` (1..=9) when the agent may control
/// the desktop.
fn agent_switch_workspace(context: &ClientContext<'_>, serial: u32, workspace: u32, now: Instant) {
    use a11y::wire::*;
    let output = super::unpack_size(context.output_size.load(Ordering::Acquire));
    let mut surfaces = context.shared.locked();
    let mut input = context.input.locked();
    let (outcome, wake) = {
        let mut hub = context.a11y.hub.locked();
        let outcome = if agent_input::busy(&input) {
            OUTCOME_BUSY
        } else {
            match hub.consumer_workspace_control(context.client_id, now) {
                Ok(()) => {
                    super::sync_surfaces_into_wm(&mut input, &surfaces);
                    if input.wm.is_phone() {
                        OUTCOME_REFUSED
                    } else {
                        let target = (workspace - 1).min(u32::from(crate::wm::MAX_WORKSPACE)) as u8;
                        let reserved = (input.reserved_top, input.reserved_bottom);
                        if input.wm.set_workspace(target, output, reserved, now) {
                            input.active_workspace = input.wm.active_workspace();
                            input.pointer_focus = None;
                            let next_focus = input.wm.focused();
                            super::set_keyboard_focus(&mut input, next_focus);
                            super::sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                        } else {
                            input.active_workspace = target;
                        }
                        OUTCOME_OK
                    }
                }
                Err(outcome) => outcome,
            }
        };
        hub.consumer_result(context.client_id, serial, outcome);
        (outcome, hub.take_wake())
    };
    drop(input);
    drop(surfaces);
    for client in wake {
        context.bell.ring(client);
    }
    if outcome == OUTCOME_OK {
        context.bell.ring_others(context.client_id);
        context.bell.ring_compositor();
    }
}

/// Checks the agent's `drag` and hands it to the main loop, which answers;
/// a refusal is answered here.
fn agent_drag(
    context: &ClientContext<'_>,
    serial: u32,
    (source, from): (u64, (i32, i32)),
    (target, to): (u64, (i32, i32)),
    now: Instant,
) {
    let output = super::unpack_size(context.output_size.load(Ordering::Acquire));
    let mut surfaces = context.shared.locked();
    let mut hub_input = context.input.locked();
    let (queued, wake) = {
        let mut hub = context.a11y.hub.locked();
        let client = context.client_id;
        let result = hub
            .consumer_input_target(client, source, &surfaces, now)
            .and_then(|from_key| {
                let to_key = hub.consumer_input_target(client, target, &surfaces, now)?;
                super::sync_surfaces_into_wm(&mut hub_input, &surfaces);
                agent_input::begin_drag(
                    &mut hub_input,
                    &mut surfaces,
                    (client, serial),
                    from_key,
                    from,
                    to_key,
                    to,
                    output,
                    now,
                )
            });
        if let Err(outcome) = result {
            hub.consumer_result(client, serial, outcome);
        }
        (result.is_ok(), hub.take_wake())
    };
    drop(hub_input);
    drop(surfaces);
    for client in wake {
        context.bell.ring(client);
    }
    if queued {
        context.bell.ring_compositor();
    }
}

/// Runs the agent's synthetic input on `window` and answers it. The broker
/// checks the window and the grant; [`agent_input::perform`] the rest.
fn agent_input(
    context: &ClientContext<'_>,
    serial: u32,
    window: u64,
    input: AgentInput,
    now: Instant,
) {
    // Lock order: surfaces, input, then the broker.
    let output = super::unpack_size(context.output_size.load(Ordering::Acquire));
    let mut surfaces = context.shared.locked();
    let mut hub_input = context.input.locked();
    let (outcome, wake) = {
        let mut hub = context.a11y.hub.locked();
        let outcome = match hub.consumer_input_target(context.client_id, window, &surfaces, now) {
            Ok(key) => {
                super::sync_surfaces_into_wm(&mut hub_input, &surfaces);
                agent_input::perform(&mut hub_input, &mut surfaces, key, input, output, now)
            }
            Err(outcome) => outcome,
        };
        hub.consumer_result(context.client_id, serial, outcome);
        (outcome, hub.take_wake())
    };
    drop(hub_input);
    drop(surfaces);
    for client in wake {
        context.bell.ring(client);
    }
    if outcome == a11y::wire::OUTCOME_OK {
        context.bell.ring_others(context.client_id);
    }
}

/// Sends queued broker work: provider events, the consumer's window list
/// and answers, and the shell's reading indicator. Costs one uncontended
/// lock for a client with nothing queued.
pub(super) fn send_a11y_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    let provider = objects
        .iter()
        .find(|(_, object)| matches!(object, Object::A11yProvider))
        .map(|(&id, _)| id);
    if context.a11y.changes_held {
        let now = Instant::now();
        context.a11y.changes_held =
            with_a11y(context, |hub, client| hub.flush_changes(client, now));
    }
    if let Some(provider) = provider {
        let (subscriptions, events) =
            with_a11y(context, super::a11y::A11yHub::take_provider_events);
        let alive = |surface: &u32| matches!(objects.get(surface), Some(Object::Surface { .. }));
        for (surface, on) in subscriptions {
            if alive(&surface) {
                connection.send(
                    provider,
                    PROVIDER_EVT_SUBSCRIBE,
                    Arguments::new().object(surface).uint(u32::from(on)),
                )?;
            }
        }
        for event in events {
            match event {
                a11y::ProviderEvent::SnapshotRequest { serial, surface } if alive(&surface) => {
                    connection.send(
                        provider,
                        PROVIDER_EVT_SNAPSHOT_REQUEST,
                        Arguments::new().uint(serial).object(surface),
                    )?;
                }
                a11y::ProviderEvent::Perform {
                    serial,
                    surface,
                    node,
                    generation,
                    action,
                    value,
                } if alive(&surface) => {
                    let (node_lo, node_hi) = split(node);
                    let (generation_lo, generation_hi) = split(generation);
                    connection.send(
                        provider,
                        PROVIDER_EVT_PERFORM,
                        Arguments::new()
                            .uint(serial)
                            .object(surface)
                            .uint(node_lo)
                            .uint(node_hi)
                            .uint(generation_lo)
                            .uint(generation_hi)
                            .uint(action)
                            .string(&value),
                    )?;
                }
                // Its surface is gone; the request times out.
                _ => {}
            }
        }
    }
    if let Some(bridge) = objects
        .iter()
        .find(|(_, object)| matches!(object, Object::A11yBridge))
        .map(|(&id, _)| id)
    {
        send_bridge_state(connection, bridge, context)?;
    }
    let consumer = objects
        .iter()
        .find(|(_, object)| matches!(object, Object::A11yConsumer))
        .map(|(&id, _)| id);
    if let Some(consumer) = consumer.filter(|_| context.a11y.hello) {
        // An agent's AI client pipes go first, once.
        if let Some((input, output)) = with_a11y(context, |hub, client| hub.take_transport(client))
        {
            connection.send_fds(
                consumer,
                CONSUMER_EVT_TRANSPORT,
                Arguments::new(),
                &[input.as_fd(), output.as_fd()],
            )?;
        }
        let now = Instant::now();
        let (windows, events) = {
            let surfaces = context.shared.locked();
            let focus = context.input.locked().keyboard_focus;
            let mut hub = context.a11y.hub.locked();
            hub.expire(context.client_id, now);
            let windows = hub.consumer_windows(context.client_id, &surfaces, focus);
            let events = hub.take_consumer_events(context.client_id);
            let wake = hub.take_wake();
            drop(hub);
            drop(surfaces);
            for client in wake {
                context.bell.ring(client);
            }
            (windows, events)
        };
        if let Some((views, focused)) = windows {
            let mut gone: Vec<u64> = context
                .a11y
                .windows_sent
                .keys()
                .filter(|id| !views.iter().any(|view| view.id == **id))
                .copied()
                .collect();
            gone.sort_unstable();
            for window in gone {
                context.a11y.windows_sent.remove(&window);
                let (lo, hi) = split(window);
                connection.send(
                    consumer,
                    CONSUMER_EVT_WINDOW_REMOVED,
                    Arguments::new().uint(lo).uint(hi),
                )?;
            }
            for view in views {
                if context.a11y.windows_sent.get(&view.id) == Some(&view) {
                    continue;
                }
                let (lo, hi) = split(view.id);
                connection.send(
                    consumer,
                    CONSUMER_EVT_WINDOW,
                    Arguments::new()
                        .uint(lo)
                        .uint(hi)
                        .string(&view.app_id)
                        .string(&view.title)
                        .uint(u32::from(view.trusted))
                        .uint(u32::from(view.focused)),
                )?;
                context.a11y.windows_sent.insert(view.id, view);
            }
            if context.a11y.focus_sent != focused {
                context.a11y.focus_sent = focused;
                let (lo, hi) = split(focused);
                connection.send(
                    consumer,
                    CONSUMER_EVT_FOCUS,
                    Arguments::new().uint(lo).uint(hi),
                )?;
            }
        }
        for event in events {
            match event {
                a11y::ConsumerEvent::Snapshot {
                    serial, file, size, ..
                } => {
                    connection.send_fd(
                        consumer,
                        CONSUMER_EVT_SNAPSHOT,
                        Arguments::new().uint(serial).uint(size),
                        file.as_fd(),
                    )?;
                }
                a11y::ConsumerEvent::Result { serial, outcome } => {
                    connection.send(
                        consumer,
                        CONSUMER_EVT_RESULT,
                        Arguments::new().uint(serial).uint(outcome),
                    )?;
                }
                a11y::ConsumerEvent::Changed(window) => {
                    let (lo, hi) = split(window);
                    connection.send(
                        consumer,
                        CONSUMER_EVT_CHANGED,
                        Arguments::new().uint(lo).uint(hi),
                    )?;
                }
                a11y::ConsumerEvent::Denied { window, reason } => {
                    let (lo, hi) = split(window);
                    connection.send(
                        consumer,
                        CONSUMER_EVT_DENIED,
                        Arguments::new().uint(lo).uint(hi).uint(reason),
                    )?;
                }
                a11y::ConsumerEvent::Access(grant) => {
                    connection.send(consumer, CONSUMER_EVT_ACCESS, Arguments::new().uint(grant))?;
                }
                a11y::ConsumerEvent::Explore { window, x, y } => {
                    let (lo, hi) = split(window);
                    connection.send(
                        consumer,
                        CONSUMER_EVT_EXPLORE,
                        Arguments::new().uint(lo).uint(hi).int(x).int(y),
                    )?;
                }
                a11y::ConsumerEvent::Key { key, pressed } => {
                    connection.send(
                        consumer,
                        CONSUMER_EVT_KEY,
                        Arguments::new().uint(key).uint(u32::from(pressed)),
                    )?;
                }
                a11y::ConsumerEvent::KeysEnded => {
                    connection.send(consumer, CONSUMER_EVT_KEYS_ENDED, Arguments::new())?;
                }
                a11y::ConsumerEvent::Command(command) => {
                    connection.send(
                        consumer,
                        CONSUMER_EVT_COMMAND,
                        Arguments::new().uint(command),
                    )?;
                }
                a11y::ConsumerEvent::Removed(window) => {
                    // Never sent as a window, or sent and since removed:
                    // either way the consumer must not keep it.
                    context.a11y.windows_sent.remove(&window);
                    let (lo, hi) = split(window);
                    connection.send(
                        consumer,
                        CONSUMER_EVT_WINDOW_REMOVED,
                        Arguments::new().uint(lo).uint(hi),
                    )?;
                }
            }
        }
    }
    if context.client_id == SHELL_CLIENT {
        let shell = objects
            .iter()
            .find(|(_, object)| matches!(object, Object::CrystalShell { .. }))
            .map(|(&id, _)| id);
        if let Some(shell) = shell {
            let (prompts, cancels, launches) = {
                let mut hub = context.a11y.hub.locked();
                let (prompts, cancels) = hub.take_consent_events();
                (prompts, cancels, hub.take_launches())
            };
            for session in cancels {
                connection.send(
                    shell,
                    protocol::SHELL_EVT_AGENT_CONSENT_CANCEL,
                    Arguments::new().uint(session),
                )?;
            }
            for (session, requester, control) in prompts {
                connection.send(
                    shell,
                    protocol::SHELL_EVT_AGENT_CONSENT,
                    Arguments::new()
                        .uint(session)
                        .string(&requester)
                        .uint(u32::from(control)),
                )?;
            }
            for (serial, app) in launches {
                connection.send(
                    shell,
                    protocol::SHELL_EVT_AGENT_LAUNCH,
                    Arguments::new().uint(serial).string(&app),
                )?;
            }
            let kinds = context.a11y.hub.locked().reading_kinds_at(Instant::now());
            if kinds != context.a11y.reading_sent {
                context.a11y.reading_sent = kinds;
                connection.send(
                    shell,
                    protocol::SHELL_EVT_A11Y_READING,
                    Arguments::new().uint(u32::from(kinds != 0)).uint(kinds),
                )?;
            }
        }
    }
    Ok(())
}

pub(super) fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
