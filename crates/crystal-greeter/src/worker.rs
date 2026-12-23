//! Per-session PAM worker process (`crystal-greeter --worker`).
//!
//! `pam_systemd` registers a logind session for the process that calls
//! `pam_open_session`, moving that process into `session-X.scope`. Running
//! each greeter or user session inside its own short-lived root worker keeps
//! the display-manager daemon in `crystal-greeter.service` so every session
//! gets a clean logind scope, `XDG_RUNTIME_DIR`, and seat ACLs, and releases
//! its VT completely when the worker closes PAM and exits.

use crate::config;
use crate::wire;
use crystal_sys::fd::{AsFd, RawFd};
use crystal_sys::net::UnixStream;
use crystal_sys::poll::PollFd;
use crystal_sys::process::{ProcessSignal, signal_process};
use crystal_sys::session::{self, Message, Pam, User};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

pub const WORKER_FD: RawFd = 3;

const SERVICE: &str = "crystal-greeter";
const GREETER_SERVICE: &str = "crystal-greeter-greeter";
const AUTOLOGIN_SERVICE: &str = "crystal-greeter-autologin";
/// Fingerprint login (`pam_fprintd`), run beside the password service.
pub const FINGERPRINT_SERVICE: &str = "crystal-fingerprint";
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

fn tty(vt: u16) -> PathBuf {
    PathBuf::from(format!("/dev/tty{vt}"))
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    if crystal_sys::process::user_id() != 0 {
        return Err("the session worker must run as root".into());
    }
    let mut stream = crystal_sys::net::take_inherited_stream(WORKER_FD)?;
    let mut reader = wire::Reader::default();
    let Some(command) = reader.read_one(&mut stream)? else {
        return Ok(());
    };
    let fields: Vec<&str> = command.iter().map(String::as_str).collect();
    match fields.as_slice() {
        ["greeter", greeter_user, vt, crystal_home] => {
            let vt: u16 = vt.parse().map_err(|_| "invalid VT")?;
            if let Err(error) = run_greeter(
                greeter_user,
                vt,
                Path::new(crystal_home),
                &mut stream,
                &mut reader,
            ) {
                let _ = wire::send(&mut stream, &["error", &error]);
            }
        }
        ["auth", user] => run_auth(SERVICE, user, &mut stream, &mut reader),
        ["auth-fingerprint", user] => {
            run_auth(FINGERPRINT_SERVICE, user, &mut stream, &mut reader);
        }
        ["autologin", user, vt, session_id, desktop_names, exec @ ..] if !exec.is_empty() => {
            let vt: u16 = vt.parse().map_err(|_| "invalid VT")?;
            let exec: Vec<String> = exec.iter().map(|s| (*s).to_owned()).collect();
            if let Err(error) = run_autologin(
                user,
                vt,
                session_id,
                desktop_names,
                &exec,
                &mut stream,
                &mut reader,
            ) {
                let _ = wire::send(&mut stream, &["error", &error]);
            }
        }
        _ => {
            let _ = wire::send(&mut stream, &["error", "unknown worker command"]);
        }
    }
    Ok(())
}

fn run_greeter(
    greeter_user: &str,
    vt: u16,
    crystal_home: &Path,
    stream: &mut UnixStream,
    reader: &mut wire::Reader,
) -> Result<(), String> {
    let user = crystal_sys::users::by_name(greeter_user).map_err(|e| e.to_string())?;
    let tty = tty(vt);
    let mut pam = Pam::start(GREETER_SERVICE, &user.name).map_err(|e| e.to_string())?;
    pam.set_tty(&tty.to_string_lossy())
        .map_err(|e| e.to_string())?;
    let vtnr = vt.to_string();
    let base = [
        ("XDG_SESSION_CLASS", "greeter"),
        ("XDG_SESSION_TYPE", "wayland"),
        ("XDG_SEAT", "seat0"),
        ("XDG_VTNR", vtnr.as_str()),
    ];
    for (name, value) in base {
        pam.set_env(name, value).map_err(|e| e.to_string())?;
    }
    pam.open_session(&mut |_| None)?;
    let mut env = pam.env();
    let home = user.home.to_string_lossy().into_owned();
    env.extend(
        [
            ("HOME", home.as_str()),
            ("USER", user.name.as_str()),
            ("LOGNAME", user.name.as_str()),
            ("SHELL", "/bin/sh"),
            ("PATH", "/usr/local/bin:/usr/bin:/bin"),
            ("CRYSTAL_GREETER_SOCKET", config::SOCKET),
        ]
        .iter()
        .chain(base.iter())
        .filter(|(name, _)| !env.iter().any(|(k, _)| k == name))
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect::<Vec<_>>(),
    );
    env.retain(|(k, _)| k != "XDG_CONFIG_HOME");
    env.push(("XDG_CONFIG_HOME".into(), config::GREETER_CONFIG_HOME.into()));
    if let Ok(lang) = std::fs::read_to_string("/etc/locale.conf")
        && let Some((_, value)) = config::values(&lang).find(|(k, _)| *k == "LANG")
    {
        env.push(("LANG".into(), value.trim_matches('"').into()));
    }
    let argv: Vec<String> = [
        crystal_home
            .join("crystal-comp")
            .to_string_lossy()
            .into_owned(),
        "--backend".into(),
        "drm".into(),
        "--seamless-exit".into(),
        "--kiosk".into(),
        crystal_home
            .join("crystal-greeter")
            .to_string_lossy()
            .into_owned(),
        "--kiosk-arg".into(),
        "--ui".into(),
    ]
    .into();
    let _ = session::activate_vt(vt);
    let mut child = session::spawn(&user, &tty, &env, &argv).map_err(|e| e.to_string())?;
    let _ = wire::send(stream, &["started"]);
    wait_child(&mut child, stream, reader);
    drop(pam);
    Ok(())
}

fn run_auth(service: &str, user: &str, stream: &mut UnixStream, reader: &mut wire::Reader) {
    let auth = (|| -> Result<(Pam, User), String> {
        let record = crystal_sys::users::by_name(user).map_err(|_| "Unknown user".to_owned())?;
        let mut pam = Pam::start(service, user).map_err(|e| e.to_string())?;
        let mut converse = |message: Message<'_>| {
            let (prompt, sent) = match message {
                Message::Secret(text) => (true, wire::send(stream, &["prompt", "secret", text])),
                Message::Visible(text) => (true, wire::send(stream, &["prompt", "visible", text])),
                Message::Info(text) => (false, wire::send(stream, &["info", text])),
                Message::Error(text) => (false, wire::send(stream, &["error", text])),
            };
            sent.ok()?;
            if !prompt {
                return None;
            }
            match reader.read_one(stream).ok().flatten() {
                Some(fields) => match fields
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    ["answer", text] => Some((*text).to_owned()),
                    _ => None,
                },
                None => None,
            }
        };
        pam.authenticate(&mut converse)?;
        if pam.account(&mut converse)? {
            converse(Message::Info(
                "Your password has expired. Choose a new one.",
            ));
            pam.change_token(&mut converse)?;
        }
        Ok((pam, record))
    })();
    let (pam, record) = match auth {
        Ok(pair) => pair,
        Err(reason) => {
            let _ = wire::send(stream, &["failed", &reason]);
            return;
        }
    };
    if wire::send(stream, &["authenticated"]).is_err() {
        return;
    }
    let Ok(Some(next)) = reader.read_one(stream) else {
        return;
    };
    let fields: Vec<&str> = next.iter().map(String::as_str).collect();
    if let ["start", vt, session_id, desktop_names, exec @ ..] = fields.as_slice()
        && !exec.is_empty()
        && let Ok(vt) = vt.parse::<u16>()
    {
        let exec: Vec<String> = exec.iter().map(|s| (*s).to_owned()).collect();
        if let Err(error) = open_and_run_user_session(
            pam,
            record,
            vt,
            session_id,
            desktop_names,
            &exec,
            stream,
            reader,
        ) {
            let _ = wire::send(stream, &["error", &error]);
        }
    }
}

fn run_autologin(
    user: &str,
    vt: u16,
    session_id: &str,
    desktop_names: &str,
    exec: &[String],
    stream: &mut UnixStream,
    reader: &mut wire::Reader,
) -> Result<(), String> {
    let record = crystal_sys::users::by_name(user).map_err(|e| e.to_string())?;
    let mut pam = Pam::start(AUTOLOGIN_SERVICE, user).map_err(|e| e.to_string())?;
    pam.authenticate(&mut |_| None)?;
    pam.account(&mut |_| None)?;
    open_and_run_user_session(
        pam,
        record,
        vt,
        session_id,
        desktop_names,
        exec,
        stream,
        reader,
    )
}

#[allow(clippy::too_many_arguments)]
fn open_and_run_user_session(
    mut pam: Pam,
    user: User,
    vt: u16,
    session_id: &str,
    desktop_names: &str,
    exec: &[String],
    stream: &mut UnixStream,
    reader: &mut wire::Reader,
) -> Result<(), String> {
    let tty = tty(vt);
    pam.set_tty(&tty.to_string_lossy())
        .map_err(|e| e.to_string())?;
    let vtnr = vt.to_string();
    let base = [
        ("XDG_SESSION_CLASS", "user"),
        ("XDG_SESSION_TYPE", "wayland"),
        ("XDG_SEAT", "seat0"),
        ("XDG_VTNR", vtnr.as_str()),
        ("XDG_SESSION_DESKTOP", session_id),
        ("XDG_CURRENT_DESKTOP", desktop_names),
    ];
    for (name, value) in base {
        if !value.is_empty() {
            pam.set_env(name, value).map_err(|e| e.to_string())?;
        }
    }
    pam.open_session(&mut |_| None)?;
    let mut env = pam.env();
    let home = user.home.to_string_lossy().into_owned();
    let shell = user.shell.to_string_lossy().into_owned();
    env.extend(
        [
            ("HOME", home.as_str()),
            ("USER", user.name.as_str()),
            ("LOGNAME", user.name.as_str()),
            ("SHELL", shell.as_str()),
            ("PATH", "/usr/local/bin:/usr/bin:/bin"),
            ("CRYSTAL_SEAMLESS_EXIT", "1"),
        ]
        .iter()
        .chain(base.iter().filter(|(_, v)| !v.is_empty()))
        .filter(|(name, _)| !env.iter().any(|(k, _)| k == name))
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect::<Vec<_>>(),
    );
    // A login shell, so the profile sets up the environment; shells that do
    // not take `"$@"` go through sh.
    let posix = ["bash", "zsh", "sh", "dash", "ksh", "mksh"].contains(
        &user
            .shell
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sh"),
    );
    let runner = if posix { shell } else { "/bin/sh".into() };
    let mut argv = vec![
        runner,
        "-l".into(),
        "-c".into(),
        "exec \"$@\"".into(),
        session_id.to_owned(),
    ];
    argv.extend(exec.iter().cloned());
    let _ = session::activate_vt(vt);
    let mut child = session::spawn(&user, &tty, &env, &argv).map_err(|e| e.to_string())?;
    let _ = wire::send(stream, &["started"]);
    wait_child(&mut child, stream, reader);
    drop(pam);
    Ok(())
}

/// Waits for `child` to exit; if the daemon asks to stop (or closes the
/// control socket), forwards `SIGTERM` and falls back to `SIGKILL` after
/// `STOP_TIMEOUT` so VT handoff never hangs.
fn wait_child(child: &mut Child, stream: &mut UnixStream, reader: &mut wire::Reader) {
    let Ok(exit) = crystal_sys::process::exit_notifier(child) else {
        let _ = child.wait();
        return;
    };
    let _ = stream.set_nonblocking(true);
    let mut stopping_until: Option<Instant> = None;
    loop {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        let timeout =
            stopping_until.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let mut fds = if stopping_until.is_some() {
            vec![PollFd::readable(exit.as_fd())]
        } else {
            vec![
                PollFd::readable(exit.as_fd()),
                PollFd::readable(stream.as_fd()),
            ]
        };
        if crystal_sys::poll::wait(&mut fds, timeout).is_err() {
            let _ = child.wait();
            return;
        }
        let child_ready = fds[0].is_ready();
        let stream_ready = fds.get(1).is_some_and(PollFd::is_ready);
        if child_ready && !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        if let Some(deadline) = stopping_until {
            if Instant::now() >= deadline {
                let _ = signal_process(child.id(), ProcessSignal::Kill);
                let _ = child.wait();
                return;
            }
            continue;
        }
        if stream_ready {
            let stop = match reader.read(stream) {
                Ok((messages, closed)) => {
                    closed
                        || messages
                            .iter()
                            .any(|m| m.first().map(String::as_str) == Some("stop"))
                }
                Err(_) => true,
            };
            if stop {
                let _ = signal_process(child.id(), ProcessSignal::Terminate);
                stopping_until = Some(Instant::now() + STOP_TIMEOUT);
            }
        }
    }
}
