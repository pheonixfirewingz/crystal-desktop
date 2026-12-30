//! Per-session PAM worker process (`crystal-greeter --worker`).
//!
//! `pam_systemd` / `pam_elogind` registers a logind session for the process
//! that calls `pam_open_session`, moving that process into a session scope.
//! Running each greeter or user session inside its own short-lived root worker
//! keeps the display-manager daemon separate so every session gets a clean
//! logind/elogind scope, `XDG_RUNTIME_DIR`, and seat ACLs, and releases its VT
//! completely when the worker closes PAM and exits. On systems without either
//! PAM session module, the worker ensures `/run/user/<uid>` exists so the
//! session still starts cleanly.

use crate::config;
use crate::wire;
use crystal_sys::fd::{AsFd, OwnedFd, RawFd};
use crystal_sys::input::{BrokerReader, BrokerRequest};
use crystal_sys::net::UnixStream;
use crystal_sys::poll::PollFd;
use crystal_sys::process::{ProcessSignal, signal_process};
use crystal_sys::session::{self, Message, Pam, User};
use crystal_sys::vt::ActiveVtWatch;
use std::io;
use std::net::Shutdown;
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
/// The Crystal session (`crystal.desktop`), the only user session whose
/// compositor gets the input broker.
const CRYSTAL_SESSION: &str = "crystal";
/// Input devices one session holds at once.
const MAX_GRANTED: usize = 64;

/// Opens the session's input devices for its compositor while the
/// session's VT is on screen, and revokes every one it gave out
/// (`EVIOCREVOKE`) as soon as another VT comes up, so the device nodes need
/// no seat ACL (`uaccess`) and no descriptor outlives a switch. The
/// compositor gets the other end as descriptor 3 (`CRYSTAL_INPUT_FD`;
/// `crystal_sys::input::use_device_broker`).
struct InputBroker {
    stream: UnixStream,
    reader: BrokerReader,
    vt: u16,
    watch: Option<ActiveVtWatch>,
    granted: Vec<(PathBuf, OwnedFd)>,
}

impl InputBroker {
    /// The broker and the end the session inherits.
    fn new(vt: u16) -> io::Result<(Self, UnixStream)> {
        let (stream, session_end) = UnixStream::pair()?;
        let mut watch = ActiveVtWatch::open().ok();
        // Reading arms the notification.
        if let Some(watch) = watch.as_mut() {
            let _ = watch.active();
        }
        Ok((
            Self {
                stream,
                reader: BrokerReader::default(),
                vt,
                watch,
                granted: Vec::new(),
            },
            session_end,
        ))
    }

    fn on_screen(&mut self) -> bool {
        let active = match self.watch.as_mut() {
            Some(watch) => watch.active(),
            None => session::active_vt(),
        };
        active.is_ok_and(|active| active == self.vt)
    }

    /// Answers what the session sent; `false` once it closed its end or
    /// sent garbage.
    fn serve(&mut self) -> bool {
        let requests = match self.reader.read(&self.stream) {
            Ok(Some(requests)) => requests,
            Ok(None) | Err(_) => {
                self.revoke_all();
                // The compositor's opens then fail at once instead of each
                // waiting out its answer timeout.
                let _ = self.stream.shutdown(Shutdown::Both);
                return false;
            }
        };
        for request in requests {
            match request {
                BrokerRequest::Open(path) => self.open(path),
                BrokerRequest::Closed(path) => self.forget(&path),
            }
        }
        true
    }

    fn open(&mut self, path: PathBuf) {
        self.forget(&path);
        let opened = if !self.on_screen() {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the session is not on screen",
            ))
        } else if self.granted.len() >= MAX_GRANTED {
            Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "too many devices",
            ))
        } else {
            crystal_sys::input::open_seat_device(&path)
        };
        let sent =
            crystal_sys::input::reply_broker_open(&self.stream, opened.as_ref().map(AsFd::as_fd));
        if let Ok(fd) = opened {
            if sent.is_ok() {
                self.granted.push((path, fd));
            } else {
                let _ = crystal_sys::input::revoke_device(fd.as_fd());
            }
        }
    }

    /// Revokes the descriptor of `path` given out before, if any.
    fn forget(&mut self, path: &Path) {
        self.granted.retain(|(granted, fd)| {
            let keep = granted != path;
            if !keep {
                let _ = crystal_sys::input::revoke_device(fd.as_fd());
            }
            keep
        });
    }

    /// Another VT may have come up: then nothing it gave out works any more.
    fn vt_changed(&mut self) {
        if !self.on_screen() {
            self.revoke_all();
        }
    }

    fn revoke_all(&mut self) {
        for (_, fd) in self.granted.drain(..) {
            let _ = crystal_sys::input::revoke_device(fd.as_fd());
        }
    }
}

impl Drop for InputBroker {
    fn drop(&mut self) {
        self.revoke_all();
    }
}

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
    ensure_runtime_dir(&user, &mut env);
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
    let (mut broker, session_end) = InputBroker::new(vt).map_err(|e| e.to_string())?;
    env.push(("CRYSTAL_INPUT_FD".into(), "3".into()));
    let _ = session::activate_vt(vt);
    let mut child = session::spawn(&user, &tty, &env, &argv, Some(session_end.as_fd()))
        .map_err(|e| e.to_string())?;
    drop(session_end);
    let _ = wire::send(stream, &["started"]);
    wait_child(&mut child, stream, reader, Some(&mut broker));
    drop(pam);
    Ok(())
}

fn run_auth(service: &str, user: &str, stream: &mut UnixStream, reader: &mut wire::Reader) {
    let auth = (|| -> Result<(Pam, User), String> {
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
        let record = settled_user(&pam, user)?;
        Ok((pam, record))
    })();
    let (pam, record) = match auth {
        Ok(pair) => pair,
        Err(reason) => {
            let _ = wire::send(stream, &["failed", &reason]);
            return;
        }
    };
    if wire::send(stream, &["authenticated", &record.name]).is_err() {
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

/// The account PAM settled on (`PAM_USER`), which a module may have mapped
/// from the name typed; `typed` when PAM cannot say.
fn settled_user(pam: &Pam, typed: &str) -> Result<User, String> {
    let name = pam
        .user()
        .ok()
        .filter(|name| config::valid_user(name))
        .unwrap_or_else(|| typed.to_owned());
    crystal_sys::users::by_name(&name).map_err(|_| "Unknown user".to_owned())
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
    let mut pam = Pam::start(AUTOLOGIN_SERVICE, user).map_err(|e| e.to_string())?;
    pam.authenticate(&mut |_| None)?;
    pam.account(&mut |_| None)?;
    let record = settled_user(&pam, user)?;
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
    ensure_runtime_dir(&user, &mut env);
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
    // Only Crystal's own session takes its input devices from the broker;
    // any other session would pass the descriptor on to whatever it runs.
    let broker = (session_id == CRYSTAL_SESSION)
        .then(|| InputBroker::new(vt))
        .transpose()
        .map_err(|e| e.to_string())?;
    let (mut broker, session_end) = match broker {
        Some((broker, end)) => (Some(broker), Some(end)),
        None => (None, None),
    };
    if session_end.is_some() {
        env.push(("CRYSTAL_INPUT_FD".into(), "3".into()));
    }
    let _ = session::activate_vt(vt);
    let mut child = session::spawn(
        &user,
        &tty,
        &env,
        &argv,
        session_end.as_ref().map(AsFd::as_fd),
    )
    .map_err(|e| e.to_string())?;
    drop(session_end);
    let _ = wire::send(stream, &["started", &user.name]);
    wait_child(&mut child, stream, reader, broker.as_mut());
    drop(pam);
    Ok(())
}

/// Ensures `XDG_RUNTIME_DIR` is present in `env` when neither `pam_systemd.so`
/// nor `pam_elogind.so` created one (e.g. minimal non-logind systems).
fn ensure_runtime_dir(user: &User, env: &mut Vec<(String, String)>) {
    if env
        .iter()
        .any(|(k, v)| k == "XDG_RUNTIME_DIR" && !v.is_empty())
    {
        return;
    }
    let dir = PathBuf::from(format!("/run/user/{}", user.uid));
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = crystal_sys::fs::set_mode(&dir, 0o700);
        let _ = crystal_sys::fs::chown(&dir, user.uid, user.gid);
        env.push(("XDG_RUNTIME_DIR".into(), dir.to_string_lossy().into_owned()));
    }
}

/// Waits for `child` to exit; if the daemon asks to stop (or closes the
/// control socket), forwards `SIGTERM` and falls back to `SIGKILL` after
/// `STOP_TIMEOUT` so VT handoff never hangs. Meanwhile it serves `broker`.
fn wait_child(
    child: &mut Child,
    stream: &mut UnixStream,
    reader: &mut wire::Reader,
    mut broker: Option<&mut InputBroker>,
) {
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
        let (child_ready, stream_ready, broker_ready, vt_ready) = {
            let mut fds = vec![PollFd::readable(exit.as_fd())];
            if stopping_until.is_none() {
                fds.push(PollFd::readable(stream.as_fd()));
            }
            let broker_at = fds.len();
            if let Some(broker) = broker.as_deref() {
                fds.push(PollFd::readable(broker.stream.as_fd()));
                if let Some(watch) = broker.watch.as_ref() {
                    fds.push(PollFd::attribute_changed(watch.as_fd()));
                }
            }
            if crystal_sys::poll::wait(&mut fds, timeout).is_err() {
                let _ = child.wait();
                return;
            }
            (
                fds[0].is_ready(),
                stopping_until.is_none() && fds[1].is_ready(),
                fds.get(broker_at).is_some_and(PollFd::is_ready),
                fds.get(broker_at + 1).is_some_and(PollFd::is_ready),
            )
        };
        if vt_ready && let Some(broker) = broker.as_deref_mut() {
            broker.vt_changed();
        }
        // The session closed its end: stop watching it.
        if broker_ready
            && let Some(serving) = broker.as_deref_mut()
            && !serving.serve()
        {
            broker = None;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_broker_refuses_and_stops_with_its_session() {
        let (mut broker, session_end) = InputBroker::new(u16::MAX).unwrap();
        crystal_sys::input::use_device_broker(session_end);
        let serving = std::thread::spawn(move || {
            let mut served = 0;
            while broker.serve() {
                served += 1;
            }
            (served, broker.granted.len())
        });
        // Not on screen (no VT 65535), and not an evdev node either way.
        let refused = crystal_sys::input::InputDevice::open(Path::new("/dev/input/event0"));
        assert!(refused.is_err());
        let refused = crystal_sys::input::InputDevice::open(Path::new("/dev/null"));
        assert!(refused.is_err());
        // Dropping the client end ends the broker.
        crystal_sys::input::use_device_broker(UnixStream::pair().unwrap().0);
        let (served, granted) = serving.join().unwrap();
        assert_eq!((served, granted), (2, 0));
    }
}
