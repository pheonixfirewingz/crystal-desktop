//! `crystal-agent`: Crystal's AI connection, an MCP server that lets an AI
//! assistant read and operate the desktop through the accessibility tree
//! instead of screenshots (`plan/accessibility.md`, "AI connection").
//!
//! Add it to an AI client as a stdio MCP server (`crystal-agent`, no
//! arguments). Started that way it has no access: it passes its standard
//! input and output to the compositor and waits ([`launcher`]). The
//! compositor then starts its own `crystal-agent` from the root-owned
//! install with a consumer connection on descriptor 3; that one serves the
//! session ([`session`]) once the person allows it in a prompt the shell
//! draws. Every session asks again.

mod apps;
mod format;
mod keys;
mod launcher;
mod mcp;
mod session;

use crystal_wayland::Connection;
use std::io;

fn main() {
    let _ = crystal_sys::process::return_large_allocations();
    if std::env::var_os(crystal_sys::net::A11Y_FD_VAR).is_none() {
        if let Err(error) = launcher::run() {
            eprintln!("crystal-agent: {error}");
            std::process::exit(1);
        }
        return;
    }
    let stream = match crystal_sys::net::take_a11y_consumer() {
        Ok((stream, kind)) if kind == "agent" => stream,
        Ok((_, kind)) => {
            eprintln!("crystal-agent: spawned as {kind}, not as the agent");
            std::process::exit(2);
        }
        Err(error) => {
            eprintln!("crystal-agent: {error}");
            std::process::exit(2);
        }
    };
    let result = Connection::from_stream(stream)
        .and_then(session::start)
        .and_then(session::Agent::run);
    match result {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {}
        Err(error) => {
            eprintln!("crystal-agent: {error}");
            std::process::exit(1);
        }
    }
}
