//! The display manager: owns the login screen and the sessions on the
//! seat's virtual terminals.
//!
//! - The login screen runs as an unprivileged system user in a logind
//!   greeter session (PAM service `crystal-greeter-greeter`, through
//!   `pam_systemd`), as `crystal-comp --kiosk crystal-greeter --ui` on its VT.
//! - It authenticates people by talking to this daemon over
//!   `/run/crystal-greeter/socket` (only the greeter user may): the daemon
//!   runs the PAM service `crystal-greeter` on a worker thread and passes
//!   each prompt to the screen and each answer back.
//! - A person who is authenticated gets a PAM session (logind registers it on
//!   the VT, which hands them the seat's devices) and their chosen
//!   `wayland-sessions` entry, run through a login shell as them.
//! - **Switching users**: a logged-in person asks for the login screen
//!   (`crystal-greeter --switch`, from Start). It opens on a free VT; picking
//!   someone already logged in returns to their VT after their password.
//!
//! The daemon sleeps in `poll` on its socket, its clients, the children's
//! exit descriptors, and the login worker's waker. Its only timer is the
//! restart back-off of a login screen that keeps crashing.

use crate::config::{self, Config, Session, State};
use crate::wire;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::net::{UnixListener, UnixStream};
use crystal_sys::poll::{PollFd, Waker};
use crystal_sys::process::{ProcessSignal, signal_process};
use crystal_sys::session::{self, Message, Pam, User};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const SERVICE: &str = "crystal-greeter";
const GREETER_SERVICE: &str = "crystal-greeter-greeter";
const AUTOLOGIN_SERVICE: &str = "crystal-greeter-autologin";
const MAX_CLIENTS: usize = 16;
const RESTART_DELAYS: [u64; 4] = [0, 1, 5, 30];

fn tty(vt: u16) -> PathBuf {
    PathBuf::from(format!("/dev/tty{vt}"))
}

fn log(message: impl std::fmt::Display) {
    eprintln!("crystal-greeter: {message}");
}

/// Something the login worker says to the daemon.
enum Event {
    Prompt { secret: bool, text: String },
    Info(String),
    Error(String),
    Done(Result<Box<(Pam, User)>, String>),
}

struct Login {
    user: String,
    session: String,
    answers: Sender<Option<String>>,
    events: Receiver<Event>,
    waker: Arc<Waker>,
}

/// Authenticates `user` with the PAM service, asking through `events`.
fn authenticate(
    user: &str,
    events: &Sender<Event>,
    answers: &Receiver<Option<String>>,
    waker: &Waker,
) -> Result<Box<(Pam, User)>, String> {
    let record = session::user(user).map_err(|_| "Unknown user".to_owned())?;
    let mut pam = Pam::start(SERVICE, user).map_err(|e| e.to_string())?;
    let mut converse = |message: Message<'_>| {
        let event = match message {
            Message::Secret(text) => Event::Prompt {
                secret: true,
                text: text.to_owned(),
            },
            Message::Visible(text) => Event::Prompt {
                secret: false,
                text: text.to_owned(),
            },
            Message::Info(text) => Event::Info(text.to_owned()),
            Message::Error(text) => Event::Error(text.to_owned()),
        };
        let prompt = matches!(event, Event::Prompt { .. });
        events.send(event).ok()?;
        waker.wake();
        if prompt {
            answers.recv().ok().flatten()
        } else {
            None
        }
    };
    pam.authenticate(&mut converse)?;
    if pam.account(&mut converse)? {
        let _ = events.send(Event::Info(
            "Your password has expired. Choose a new one.".into(),
        ));
        waker.wake();
        pam.change_token(&mut converse)?;
    }
    Ok(Box::new((pam, record)))
}

struct Greeter {
    vt: u16,
    child: Child,
    exit: OwnedFd,
    _pam: Pam,
    /// The VT to return to when the screen is dismissed (user switching).
    back_to: Option<u16>,
    client: Option<Client>,
}

struct Running {
    user: String,
    uid: u32,
    vt: u16,
    child: Child,
    exit: OwnedFd,
    _pam: Pam,
}

struct Client {
    stream: UnixStream,
    reader: wire::Reader,
    uid: u32,
}

pub struct Daemon {
    config: Config,
    state: State,
    listener: UnixListener,
    greeter_uid: u32,
    greeter: Option<Greeter>,
    sessions: Vec<Running>,
    login: Option<Login>,
    /// Logged-in people asking to switch users.
    controls: Vec<Client>,
    restarts: usize,
    restart_at: Option<(Instant, u16, Option<u16>)>,
    power: Vec<Child>,
}

impl Daemon {
    pub fn new(config: Config) -> io::Result<Self> {
        let greeter = session::user(&config.greeter_user).map_err(|_| {
            io::Error::other(format!(
                "the login screen's user {} does not exist; create it with session/install.sh --greeter",
                config.greeter_user
            ))
        })?;
        std::fs::create_dir_all(config::SOCKET_DIR)?;
        crystal_sys::fs::set_mode(Path::new(config::SOCKET_DIR), 0o755)?;
        let _ = std::fs::remove_file(config::SOCKET);
        let listener = UnixListener::bind(config::SOCKET)?;
        // Anyone may connect; the daemon checks who did (SO_PEERCRED).
        crystal_sys::fs::set_mode(Path::new(config::SOCKET), 0o666)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            config,
            state: State::load(),
            listener,
            greeter_uid: greeter.uid,
            greeter: None,
            sessions: Vec::new(),
            login: None,
            controls: Vec::new(),
            restarts: 0,
            restart_at: None,
            power: Vec::new(),
        })
    }

    fn crystal_home(&self) -> PathBuf {
        self.config.crystal_home.clone().unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| PathBuf::from("/usr/lib/crystal"))
        })
    }

    fn find_session(&self, id: &str) -> Option<Session> {
        let sessions = config::sessions();
        sessions
            .iter()
            .find(|session| session.id == id)
            .or_else(|| sessions.first())
            .cloned()
    }

    /// Copies the system keyboard layout into the login screen's settings,
    /// so passwords read the characters the keys are labelled with.
    fn prepare_greeter_home(&self, user: &User) {
        let Some(layout) = crystal_config::system_keyboard() else {
            return;
        };
        let dir = user.home.join(".config/crystal");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join("config.json");
        if let Ok((mut store, _)) = crystal_config::ConfigStore::open_resilient(path.clone()) {
            let mut config = store.current().clone();
            config.keyboard_layout = layout.layout;
            config.keyboard_variant = layout.variant;
            config.keyboard_options = layout.options;
            config.keyboard_model = layout.model;
            config.animations = false;
            let _ = store.save(config);
        }
        for path in [user.home.join(".config"), dir.clone(), path] {
            let _ = crystal_sys::fs::chown(&path, user.uid, user.gid);
        }
    }

    fn start_greeter(&mut self, vt: u16, back_to: Option<u16>) -> io::Result<()> {
        let user = session::user(&self.config.greeter_user)?;
        let tty = tty(vt);
        let mut pam = Pam::start(GREETER_SERVICE, &user.name)?;
        pam.set_tty(&tty.to_string_lossy())?;
        let vtnr = vt.to_string();
        let base = [
            ("XDG_SESSION_CLASS", "greeter"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_SEAT", "seat0"),
            ("XDG_VTNR", vtnr.as_str()),
        ];
        for (name, value) in base {
            pam.set_env(name, value)?;
        }
        pam.open_session(&mut |_| None).map_err(io::Error::other)?;
        self.prepare_greeter_home(&user);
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
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        if let Ok(lang) = std::fs::read_to_string("/etc/locale.conf")
            && let Some((_, value)) = config::values(&lang).find(|(k, _)| *k == "LANG")
        {
            env.push(("LANG".into(), value.trim_matches('"').into()));
        }
        let home_dir = self.crystal_home();
        let argv: Vec<String> = [
            home_dir.join("crystal-comp").to_string_lossy().into_owned(),
            "--backend".into(),
            "drm".into(),
            "--kiosk".into(),
            home_dir
                .join("crystal-greeter")
                .to_string_lossy()
                .into_owned(),
            "--kiosk-arg".into(),
            "--ui".into(),
        ]
        .into();
        let _ = session::activate_vt(vt);
        let child = session::spawn(&user, &tty, &env, &argv)?;
        let exit = crystal_sys::process::exit_notifier(&child)?;
        log(format_args!("login screen on VT {vt}"));
        self.greeter = Some(Greeter {
            vt,
            child,
            exit,
            _pam: pam,
            back_to,
            client: None,
        });
        Ok(())
    }

    fn stop_greeter(&mut self) {
        self.login = None;
        if let Some(mut greeter) = self.greeter.take() {
            let _ = signal_process(greeter.child.id(), ProcessSignal::Terminate);
            let _ = greeter.child.wait();
            let _ = session::release_tty(&tty(greeter.vt));
        }
    }

    fn start_session(
        &mut self,
        mut pam: Pam,
        user: User,
        session: &Session,
        vt: u16,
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
            ("XDG_SESSION_DESKTOP", session.id.as_str()),
            ("XDG_CURRENT_DESKTOP", session.desktop_names.as_str()),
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
            ]
            .iter()
            .chain(base.iter().filter(|(_, v)| !v.is_empty()))
            .filter(|(name, _)| !env.iter().any(|(k, _)| k == name))
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<Vec<_>>(),
        );
        // A login shell, so the profile sets up the environment; shells
        // that do not take `"$@"` go through sh.
        let posix = ["bash", "zsh", "sh", "dash", "ksh", "mksh"].contains(
            &user
                .shell
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("sh"),
        );
        let runner = if posix {
            shell.clone()
        } else {
            "/bin/sh".into()
        };
        let mut argv = vec![
            runner,
            "-l".into(),
            "-c".into(),
            "exec \"$@\"".into(),
            session.id.clone(),
        ];
        argv.extend(session.exec.iter().cloned());
        let _ = session::activate_vt(vt);
        let child = session::spawn(&user, &tty, &env, &argv).map_err(|e| e.to_string())?;
        let exit = crystal_sys::process::exit_notifier(&child).map_err(|e| e.to_string())?;
        log(format_args!(
            "{} logged in on VT {vt} ({})",
            user.name, session.id
        ));
        self.sessions.push(Running {
            user: user.name,
            uid: user.uid,
            vt,
            child,
            exit,
            _pam: pam,
        });
        Ok(())
    }

    fn autologin(&mut self) -> bool {
        let Some(user) = self.config.autologin.clone() else {
            return false;
        };
        let session_id = self
            .config
            .autologin_session
            .clone()
            .or_else(|| self.state.session_of(&user).map(str::to_owned))
            .unwrap_or_else(|| "crystal".into());
        let Some(session) = self.find_session(&session_id) else {
            return false;
        };
        let result = (|| {
            let record = session::user(&user).map_err(|e| e.to_string())?;
            let mut pam = Pam::start(AUTOLOGIN_SERVICE, &user).map_err(|e| e.to_string())?;
            pam.authenticate(&mut |_| None)?;
            pam.account(&mut |_| None)?;
            self.start_session(pam, record, &session, self.config.vt)
        })();
        match result {
            Ok(()) => true,
            Err(error) => {
                log(format_args!("automatic login of {user} failed: {error}"));
                false
            }
        }
    }

    fn send(&mut self, fields: &[&str]) {
        if let Some(client) = self.greeter.as_mut().and_then(|g| g.client.as_mut())
            && wire::send(&mut client.stream, fields).is_err()
            && let Some(greeter) = &mut self.greeter
        {
            greeter.client = None;
        }
    }

    fn hello(&mut self) {
        let switching = self.greeter.as_ref().is_some_and(|g| g.back_to.is_some());
        self.send(&["mode", if switching { "switch" } else { "login" }]);
        if let Some(user) = self.state.last_user.clone() {
            let session = self.state.session_of(&user).unwrap_or("").to_owned();
            self.send(&["last", &user, &session]);
        }
        let active: Vec<String> = self.sessions.iter().map(|s| s.user.clone()).collect();
        for user in active {
            self.send(&["active", &user]);
        }
    }

    fn greeter_message(&mut self, message: Vec<String>) {
        let fields: Vec<&str> = message.iter().map(String::as_str).collect();
        match fields.as_slice() {
            ["hello"] => self.hello(),
            ["login", user, session] if config::valid_user(user) => {
                let (answers_tx, answers_rx) = channel();
                let (events_tx, events_rx) = channel();
                let Ok(waker) = Waker::new().map(Arc::new) else {
                    return;
                };
                let (name, wake) = ((*user).to_owned(), Arc::clone(&waker));
                let spawned = std::thread::Builder::new()
                    .name("greeter-login".into())
                    .spawn(move || {
                        let result = authenticate(&name, &events_tx, &answers_rx, &wake);
                        let _ = events_tx.send(Event::Done(result));
                        wake.wake();
                    });
                if spawned.is_ok() {
                    self.login = Some(Login {
                        user: (*user).to_owned(),
                        session: (*session).to_owned(),
                        answers: answers_tx,
                        events: events_rx,
                        waker,
                    });
                }
            }
            ["answer", text] => {
                if let Some(login) = &self.login {
                    let _ = login.answers.send(Some((*text).to_owned()));
                }
            }
            ["cancel"] => {
                if let Some(login) = self.login.take() {
                    let _ = login.answers.send(None);
                }
            }
            ["back"] => {
                if let Some(vt) = self.greeter.as_ref().and_then(|g| g.back_to) {
                    self.stop_greeter();
                    let _ = session::activate_vt(vt);
                }
            }
            ["power", action @ ("poweroff" | "reboot" | "suspend")] => {
                let mut command = std::process::Command::new("systemctl");
                command.arg(action);
                if let Ok(child) = crystal_sys::process::spawn(&mut command) {
                    self.power.push(child);
                }
            }
            _ => {}
        }
    }

    fn login_events(&mut self) {
        let Some(login) = &self.login else {
            return;
        };
        let _ = login.waker.drain();
        let mut events = Vec::new();
        while let Ok(event) = login.events.try_recv() {
            events.push(event);
        }
        for event in events {
            match event {
                Event::Prompt { secret, text } => {
                    self.send(&["prompt", if secret { "secret" } else { "visible" }, &text]);
                }
                Event::Info(text) => self.send(&["info", &text]),
                Event::Error(text) => self.send(&["error", &text]),
                Event::Done(Err(reason)) => {
                    self.login = None;
                    self.send(&["failed", &reason]);
                }
                Event::Done(Ok(done)) => {
                    let Some(login) = self.login.take() else {
                        return;
                    };
                    let (pam, user) = *done;
                    self.finish_login(pam, user, &login.user, &login.session);
                }
            }
        }
    }

    fn finish_login(&mut self, pam: Pam, user: User, name: &str, session_id: &str) {
        self.state.remember(name, session_id);
        self.state.save();
        if let Some(vt) = self.sessions.iter().find(|s| s.user == name).map(|s| s.vt) {
            // Already logged in: go back to that session.
            drop(pam);
            self.send(&["success"]);
            self.stop_greeter();
            let _ = session::activate_vt(vt);
            return;
        }
        let Some(session) = self.find_session(session_id) else {
            self.send(&["failed", "No session is installed to start"]);
            return;
        };
        self.send(&["success"]);
        let vt = self.greeter.as_ref().map_or(self.config.vt, |g| g.vt);
        self.stop_greeter();
        if let Err(error) = self.start_session(pam, user, &session, vt) {
            log(format_args!("cannot start {name}'s session: {error}"));
            let _ = self.start_greeter(vt, None);
        }
    }

    fn accept(&mut self) {
        while let Ok((stream, _)) = self.listener.accept() {
            let Some(uid) = crystal_sys::net::peer_uid(&stream) else {
                continue;
            };
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let client = Client {
                stream,
                reader: wire::Reader::default(),
                uid,
            };
            if uid == self.greeter_uid
                && let Some(greeter) = &mut self.greeter
            {
                greeter.client = Some(client);
            } else if self.sessions.iter().any(|s| s.uid == uid)
                && self.controls.len() < MAX_CLIENTS
            {
                self.controls.push(client);
            }
        }
    }

    fn control_message(&mut self, uid: u32, message: &[String]) {
        if message.first().map(String::as_str) != Some("switch") {
            return;
        }
        let from = session::active_vt()
            .ok()
            .filter(|vt| self.sessions.iter().any(|s| s.uid == uid && s.vt == *vt))
            .or_else(|| self.sessions.iter().find(|s| s.uid == uid).map(|s| s.vt));
        if let Some(greeter) = &mut self.greeter {
            greeter.back_to = from;
            let vt = greeter.vt;
            let _ = session::activate_vt(vt);
            return;
        }
        match session::free_vt() {
            Ok(vt) => {
                if let Err(error) = self.start_greeter(vt, from) {
                    log(format_args!("cannot open the login screen: {error}"));
                }
            }
            Err(error) => log(error),
        }
    }

    fn reap(&mut self) {
        // The login screen.
        let greeter_vt = self.greeter.as_mut().and_then(|greeter| {
            (!matches!(greeter.child.try_wait(), Ok(None))).then_some(greeter.vt)
        });
        if let Some(vt) = greeter_vt {
            let back_to = self.greeter.as_ref().and_then(|g| g.back_to);
            self.login = None;
            if let Some(greeter) = self.greeter.take() {
                let _ = session::release_tty(&tty(greeter.vt));
            }
            log("the login screen exited");
            let delay = RESTART_DELAYS[self.restarts.min(RESTART_DELAYS.len() - 1)];
            self.restarts += 1;
            self.restart_at = Some((Instant::now() + Duration::from_secs(delay), vt, back_to));
        }
        // Sessions.
        let mut ended = Vec::new();
        self.sessions.retain_mut(|running| {
            if matches!(running.child.try_wait(), Ok(None)) {
                return true;
            }
            ended.push((running.user.clone(), running.vt));
            false
        });
        for (user, vt) in ended {
            log(format_args!("{user} logged out"));
            let _ = session::release_tty(&tty(vt));
            self.restarts = 0;
            match &self.greeter {
                Some(greeter) => {
                    let _ = session::activate_vt(greeter.vt);
                }
                None => {
                    if let Err(error) = self.start_greeter(vt, None) {
                        log(format_args!("cannot open the login screen: {error}"));
                    }
                }
            }
        }
        self.power
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    pub fn run(mut self) -> io::Result<()> {
        if !self.autologin() {
            self.start_greeter(self.config.vt, None)?;
        }
        loop {
            let timeout = self
                .restart_at
                .map(|(at, _, _)| at.saturating_duration_since(Instant::now()));
            let mut fds = vec![PollFd::readable(self.listener.as_fd())];
            let mut kinds = vec![0usize];
            if let Some(greeter) = &self.greeter {
                fds.push(PollFd::readable(greeter.exit.as_fd()));
                kinds.push(1);
                if let Some(client) = &greeter.client {
                    fds.push(PollFd::readable(client.stream.as_fd()));
                    kinds.push(2);
                }
            }
            if let Some(login) = &self.login {
                fds.push(PollFd::readable(login.waker.as_fd()));
                kinds.push(3);
            }
            for running in &self.sessions {
                fds.push(PollFd::readable(running.exit.as_fd()));
                kinds.push(1);
            }
            for client in &self.controls {
                fds.push(PollFd::readable(client.stream.as_fd()));
                kinds.push(4);
            }
            crystal_sys::poll::wait(&mut fds, timeout)?;
            let ready: Vec<usize> = fds
                .iter()
                .zip(&kinds)
                .filter(|(fd, _)| fd.is_ready())
                .map(|(_, kind)| *kind)
                .collect();
            drop(fds);
            if let Some((at, vt, back_to)) = self.restart_at
                && Instant::now() >= at
            {
                self.restart_at = None;
                if self.greeter.is_none()
                    && let Err(error) = self.start_greeter(vt, back_to)
                {
                    log(format_args!("cannot open the login screen: {error}"));
                    self.restart_at = Some((Instant::now() + Duration::from_secs(30), vt, back_to));
                }
            }
            if ready.contains(&0) {
                self.accept();
            }
            if ready.contains(&2) {
                let read = self
                    .greeter
                    .as_mut()
                    .and_then(|g| g.client.as_mut())
                    .map(|client| client.reader.read(&mut client.stream));
                match read {
                    Some(Ok((messages, closed))) => {
                        for message in messages {
                            self.greeter_message(message);
                        }
                        if closed && let Some(greeter) = &mut self.greeter {
                            greeter.client = None;
                        }
                    }
                    Some(Err(_)) => {
                        if let Some(greeter) = &mut self.greeter {
                            greeter.client = None;
                        }
                    }
                    None => {}
                }
            }
            if ready.contains(&3) {
                self.login_events();
            }
            if ready.contains(&4) {
                let mut controls = std::mem::take(&mut self.controls);
                let mut requests = Vec::new();
                controls.retain_mut(|client| match client.reader.read(&mut client.stream) {
                    Ok((messages, closed)) => {
                        requests.extend(messages.into_iter().map(|m| (client.uid, m)));
                        !closed
                    }
                    Err(_) => false,
                });
                self.controls = controls;
                for (uid, message) in requests {
                    self.control_message(uid, &message);
                }
            }
            if ready.contains(&1) {
                self.reap();
            }
        }
    }
}
