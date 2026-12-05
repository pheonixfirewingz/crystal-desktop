//! Accessibility provider/consumer Wayland dispatch and event delivery.

use super::{
    A11yHub, ClientContext, Object, SHELL_CLIENT, SurfaceSnapshot, protocol, protocol_error,
};
use crate::a11y::{self, ConsumerKind};
use crystal_sys::fd::AsFd;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::time::Instant;

/// Runs `f` on the accessibility broker, then wakes the client threads it
/// queued work for (after the lock is released).
pub(super) fn with_a11y<R>(
    context: &ClientContext<'_>,
    f: impl FnOnce(&mut A11yHub, u64) -> R,
) -> R {
    let (result, wake) = {
        let mut hub = context.a11y.hub.lock().unwrap();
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
        let surfaces = context.shared.lock().unwrap();
        let mut hub = context.a11y.hub.lock().unwrap();
        let result = f(&mut hub, context.client_id, &surfaces);
        (result, hub.take_wake())
    };
    for client in wake {
        context.bell.ring(client);
    }
    result
}

/// Sends `wl_display.error` for an accessibility protocol error, then fails
/// the connection.
fn a11y_error(connection: &mut Connection, object: u32, code: u32, message: &str) -> io::Error {
    let _ = connection.send(
        1,
        0,
        Arguments::new().object(object).uint(code).string(message),
    );
    protocol_error(message)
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
                        connection,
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
                return Err(a11y_error(connection, id, code, text));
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
                    connection,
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
                        connection,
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

/// `crystal_a11y_consumer_v1` requests (only on consumer connections).
pub(super) fn dispatch_a11y_consumer(
    connection: &mut Connection,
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
            return Err(a11y_error(
                connection,
                id,
                CONSUMER_ERROR_NO_HELLO,
                "second a11y hello",
            ));
        }
        if ConsumerKind::from_wire(claimed) != Some(kind) {
            return Err(a11y_error(
                connection,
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
            connection,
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
                    connection,
                    id,
                    CONSUMER_ERROR_BAD_ACTION,
                    "unknown a11y action",
                ));
            };
            if value.len() > crystal_wayland::a11y::MAX_STRING_BYTES
                || (action != crystal_wayland::a11y::Action::SetValue && !value.is_empty())
            {
                return Err(a11y_error(
                    connection,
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
        _ => return Err(protocol_error("invalid crystal_a11y_consumer_v1 opcode")),
    }
    Ok(())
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
    let consumer = objects
        .iter()
        .find(|(_, object)| matches!(object, Object::A11yConsumer))
        .map(|(&id, _)| id);
    if let Some(consumer) = consumer.filter(|_| context.a11y.hello) {
        let now = Instant::now();
        let (windows, events) = {
            let surfaces = context.shared.lock().unwrap();
            let focus = context.input.lock().unwrap().keyboard_focus;
            let mut hub = context.a11y.hub.lock().unwrap();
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
            let kinds = context
                .a11y
                .hub
                .lock()
                .unwrap()
                .reading_kinds_at(Instant::now());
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
