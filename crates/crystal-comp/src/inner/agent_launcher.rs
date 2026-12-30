//! `crystal_agent_launcher_v1`: an AI client's `crystal-agent` passes its
//! standard input and output here, and the compositor's loop starts its own
//! `crystal-agent` from the root-owned install for the session
//! (`plan/accessibility.md`, "AI connection"). The caller gets no consumer
//! connection, only `ended` when the session is over.

use super::{AgentLaunch, ClientContext, Object, object_error, protocol_error};
use crate::a11y::wire::{
    LAUNCHER_ERROR_ALREADY_STARTED, LAUNCHER_EVT_ENDED, LAUNCHER_REQ_DESTROY, LAUNCHER_REQ_START,
};
use crate::sync::Locked;
use crystal_wayland::{Arguments, Connection, Message};
use std::collections::HashMap;
use std::io;

/// Launches waiting for the compositor's loop; more are refused as busy.
const MAX_QUEUED: usize = 4;
/// Longest requester name shown in the prompt, in bytes.
pub(crate) const MAX_REQUESTER: usize = 64;

/// The name the AI client (the parent of the `crystal-agent` that asked)
/// gave itself, for the prompt. The program picks it, so it is a hint.
fn requester(pid: Option<u32>) -> String {
    let name = pid
        .and_then(crystal_sys::process::parent_pid)
        .and_then(crystal_sys::process::name)
        .map(|name| crate::a11y::clean_text(&name))
        .filter(|name| !name.trim().is_empty());
    match name {
        Some(name) => super::truncate_utf8(&name, MAX_REQUESTER).to_owned(),
        None => "An unknown program".to_owned(),
    }
}

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let id = message.sender_id;
    match message.opcode {
        LAUNCHER_REQ_DESTROY => {
            objects.remove(&id);
            connection.unregister_interface(id);
            let mut input = context.input.locked();
            input.agent_launchers_gone.push((context.client_id, id));
            drop(input);
            context.bell.ring_compositor();
        }
        LAUNCHER_REQ_START => {
            let Some(Object::AgentLauncher { started }) = objects.get_mut(&id) else {
                unreachable!("dispatch routes only launchers here");
            };
            if *started {
                return Err(object_error(
                    id,
                    LAUNCHER_ERROR_ALREADY_STARTED,
                    "crystal_agent_launcher_v1.start sent twice",
                ));
            }
            *started = true;
            if message.fds.len() != 2 {
                return Err(protocol_error("start needs its input and output"));
            }
            let output = message.fds.pop().expect("two descriptors");
            let input_fd = message.fds.pop().expect("two descriptors");
            let mut input = context.input.locked();
            let pid = input.client_pids.get(&context.client_id).copied();
            if input.agent_launches.len() >= MAX_QUEUED {
                input
                    .agent_ended
                    .push_back((context.client_id, id, crate::a11y::wire::ENDED_BUSY));
                drop(input);
                context.bell.ring(context.client_id);
                return Ok(());
            }
            input.agent_launches.push_back(AgentLaunch {
                client: context.client_id,
                object: id,
                input: input_fd,
                output,
                requester: requester(pid),
            });
            drop(input);
            context.bell.ring_compositor();
        }
        _ => return Err(protocol_error("invalid crystal_agent_launcher_v1 opcode")),
    }
    Ok(())
}

/// Tells this client's launchers that their sessions ended.
pub(super) fn send_pending(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    if !objects
        .values()
        .any(|object| matches!(object, Object::AgentLauncher { .. }))
    {
        return Ok(());
    }
    let ended: Vec<(u32, u32)> = {
        let mut input = context.input.locked();
        let mut mine = Vec::new();
        input.agent_ended.retain(|&(client, object, reason)| {
            if client == context.client_id {
                mine.push((object, reason));
                false
            } else {
                true
            }
        });
        mine
    };
    for (object, reason) in ended {
        if matches!(objects.get(&object), Some(Object::AgentLauncher { .. })) {
            connection.send(object, LAUNCHER_EVT_ENDED, Arguments::new().uint(reason))?;
        }
    }
    Ok(())
}
