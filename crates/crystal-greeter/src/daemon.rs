//! The display manager: owns the login screen and the sessions on the
//! seat's virtual terminals.
//!
//! - Every PAM session (the login screen and each user session) runs inside
//!   its own root worker process (`crystal-greeter --worker`). `pam_systemd`
//!   moves the process that calls `pam_open_session` into `session-X.scope`;
//!   keeping PAM inside per-session workers leaves this daemon in
//!   `crystal-greeter.service` so each session gets its own logind scope,
//!   `XDG_RUNTIME_DIR`, and seat ACLs, and releases its VT cleanly on exit.
//! - The login screen runs as an unprivileged system user in a logind
//!   greeter session (PAM service `crystal-greeter-greeter`), as
//!   `crystal-comp --kiosk crystal-greeter --ui` on its VT.
//! - It authenticates people by talking to this daemon over
//!   `/run/crystal-greeter/socket` (only the greeter user may): the daemon
//!   spawns a login worker that runs the PAM service `crystal-greeter` and
//!   relays each prompt and answer over a private socketpair.
//! - Selecting a person on the login screen applies their Crystal theme
//!   (wallpaper, adaptive light/dark side, accent, blur, night light,
//!   keyboard layout, and 12h/24h clock) to the greeter.
//! - **Fingerprints**: while someone is selected, a second login worker runs
//!   the PAM service `crystal-fingerprint` (`pam_fprintd`) beside the
//!   password. Whichever authenticates first starts the session chosen in
//!   the session menu (the person's last one until the menu changes).
//! - **Switching users**: a logged-in person asks for the login screen
//!   (`crystal-greeter --switch`, from Start). It opens on a free VT; picking
//!   someone already logged in returns to their VT after their password.

use crate::config::{self, Config, Session, State};
use crate::setup;
use crate::wire;
use crate::worker;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::net::{UnixListener, UnixStream};
use crystal_sys::poll::PollFd;
use crystal_sys::session::{self, User};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

const MAX_CLIENTS: usize = 16;
const RESTART_DELAYS: [u64; 4] = [0, 1, 5, 30];
const MAX_WALLPAPER_BYTES: u64 = 64 * 1024 * 1024;
const MAX_AVATAR_BYTES: u64 = 16 * 1024 * 1024;
/// Largest `~/.config/crystal/config.json` the daemon reads.
const MAX_USER_CONFIG_BYTES: u64 = 1024 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Grace period for a cancelled login worker before `SIGKILL`.
const CANCEL_KILL_DELAY: Duration = Duration::from_secs(2);
/// Upper bound on waiting for the greeter worker (exceeds worker's 5s `STOP_TIMEOUT`).
const GREETER_STOP_TIMEOUT: Duration = Duration::from_secs(7);
/// How long a worker may take to open a session (`pam_open_session`, which
/// may mount a network home) and start it before it is given up on.
const START_TIMEOUT: Duration = Duration::from_secs(120);

fn tty(vt: u16) -> PathBuf {
    PathBuf::from(format!("/dev/tty{vt}"))
}

fn log(message: impl std::fmt::Display) {
    eprintln!("crystal-greeter: {message}");
}

struct Login {
    user: String,
    session: String,
    child: Child,
    exit: OwnedFd,
    stream: UnixStream,
    reader: wire::Reader,
}

/// Where a worker starting the login screen stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Opening the PAM session; its answer is read from the poll loop.
    Starting,
    Started,
    /// It said it failed or closed its end; its exit is awaited.
    Failed,
}

struct Greeter {
    vt: u16,
    child: Child,
    exit: OwnedFd,
    worker: UnixStream,
    reader: wire::Reader,
    phase: Phase,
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
    /// Kept open while the session runs; dropping it asks the worker to stop.
    _worker: UnixStream,
}

/// A user session whose worker is opening it. The daemon keeps serving
/// everyone else meanwhile: PAM modules may take long.
struct Starting {
    user: String,
    vt: u16,
    session: String,
    child: Child,
    exit: OwnedFd,
    stream: UnixStream,
    reader: wire::Reader,
    deadline: Instant,
}

/// What a starting worker said.
enum Started {
    Waiting,
    /// Running, as this account (`PAM_USER`).
    Running(String),
    Failed(String),
}

impl Starting {
    fn poll(&mut self) -> Started {
        let (messages, closed) = match self.reader.read(&mut self.stream) {
            Ok(pair) => pair,
            Err(error) => return Started::Failed(error.to_string()),
        };
        for message in messages {
            match message.first().map(String::as_str) {
                Some("started") => {
                    let name = message
                        .get(1)
                        .filter(|name| config::valid_user(name))
                        .cloned()
                        .unwrap_or_else(|| self.user.clone());
                    return Started::Running(name);
                }
                Some("error") => {
                    return Started::Failed(
                        message
                            .get(1)
                            .cloned()
                            .unwrap_or_else(|| "session worker failed".into()),
                    );
                }
                _ => {}
            }
        }
        if closed || !matches!(self.child.try_wait(), Ok(None)) {
            Started::Failed("session worker exited before starting".into())
        } else if Instant::now() >= self.deadline {
            Started::Failed("the session took too long to start".into())
        } else {
            Started::Waiting
        }
    }
}

struct Client {
    stream: UnixStream,
    reader: wire::Reader,
    uid: u32,
}

/// A cancelled worker being reaped asynchronously without blocking the daemon.
struct Dying {
    child: Child,
    exit: OwnedFd,
    kill_at: Instant,
    killed: bool,
}

/// First-run setup joining Wi-Fi. The daemon runs `nmcli`, not the
/// login screen: NetworkManager saves a connection every account shares
/// only for an administrator (`settings.modify.system`).
struct WifiJoin {
    child: Child,
    exit: OwnedFd,
    ssid: String,
    deadline: Instant,
}

/// First-run setup enrolling a recovery key (and optional TPM2 + PIN) via
/// `/usr/bin/crystal-secure-setup`.
struct SecureSetup {
    child: Child,
    exit: OwnedFd,
    deadline: Instant,
}

pub struct Daemon {
    config: Config,
    /// This program's path, read once at startup: after an update replaces
    /// the file, Linux reports the running one as `… (deleted)`, which
    /// cannot be started.
    exe: PathBuf,
    state: State,
    listener: UnixListener,
    greeter_uid: u32,
    greeter: Option<Greeter>,
    sessions: Vec<Running>,
    /// Sessions whose workers are still opening them.
    starting: Vec<Starting>,
    login: Option<Login>,
    /// The fingerprint worker for the selected person.
    fingerprint: Option<Login>,
    /// The session menu's choice, for fingerprint logins.
    chosen_session: Option<String>,
    /// Logged-in people asking to switch users.
    controls: Vec<Client>,
    restarts: usize,
    restart_at: Option<(Instant, u16, Option<u16>)>,
    power: Vec<Child>,
    wifi_join: Option<WifiJoin>,
    secure_setup: Option<SecureSetup>,
    dying: Vec<Dying>,
    staged_wallpaper: Option<PathBuf>,
    wallpaper_gen: u64,
    staged_avatars: Vec<(String, Option<PathBuf>)>,
    /// Reads of users' files: timed-out kinds to skip, and readers that
    /// would not exit, still to reap.
    reads: UserReads,
    avatar_gen: u64,
    current_theme: (String, bool),
    greeter_config: crystal_config::Config,
}

impl Daemon {
    pub fn new(config: Config) -> io::Result<Self> {
        let greeter = crystal_sys::users::by_name(&config.greeter_user).map_err(|_| {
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
            exe: std::env::current_exe()?,
            state: State::load(),
            listener,
            greeter_uid: greeter.uid,
            greeter: None,
            sessions: Vec::new(),
            starting: Vec::new(),
            login: None,
            fingerprint: None,
            chosen_session: None,
            controls: Vec::new(),
            restarts: 0,
            restart_at: None,
            power: Vec::new(),
            wifi_join: None,
            secure_setup: None,
            dying: Vec::new(),
            staged_wallpaper: None,
            wallpaper_gen: 0,
            staged_avatars: Vec::new(),
            reads: UserReads::default(),
            avatar_gen: 0,
            current_theme: (crystal_config::Config::default().wallpaper, true),
            greeter_config: crystal_config::Config::default(),
        })
    }

    fn crystal_home(&self) -> PathBuf {
        self.config.crystal_home.clone().unwrap_or_else(|| {
            self.exe
                .parent()
                .map_or_else(|| PathBuf::from("/usr/lib/crystal"), Path::to_path_buf)
        })
    }

    fn spawn_worker(&self) -> io::Result<(Child, OwnedFd, UnixStream)> {
        let (parent, child_end) = UnixStream::pair()?;
        let mut command = std::process::Command::new(&self.exe);
        command.arg("--worker");
        let child = crystal_sys::process::spawn_with_fd(
            &mut command,
            child_end.as_fd(),
            worker::WORKER_FD,
        )?;
        drop(child_end);
        let exit = crystal_sys::process::exit_notifier(&child)?;
        Ok((child, exit, parent))
    }

    fn find_session(&self, id: &str) -> Option<Session> {
        let sessions = config::sessions();
        sessions
            .iter()
            .find(|session| session.id == id)
            .or_else(|| sessions.first())
            .cloned()
    }

    fn initial_selected_user(&self) -> Option<String> {
        let people = config::people();
        if let Some(last) = &self.state.last_user
            && people.iter().any(|person| &person.user == last)
        {
            return Some(last.clone());
        }
        people.first().map(|person| person.user.clone())
    }

    fn remove_staged_wallpaper(&mut self) {
        if let Some(path) = self.staged_wallpaper.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    fn remove_staged_avatars(&mut self) {
        for (_, path) in self.staged_avatars.drain(..) {
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Stages a user's custom wallpaper into `/run/crystal-greeter` owned
    /// by `greeter_user` (mode `0600`) so the unprivileged login screen and
    /// compositor can read it even when the user's home directory is `0700`.
    fn stage_wallpaper(&mut self, source: &Path, owner: &User, greeter: &User) -> Option<String> {
        let (bytes, extension) = wallpaper_bytes(
            read_user_file(
                &mut self.reads,
                UserFile::Wallpaper,
                source,
                owner,
                MAX_WALLPAPER_BYTES,
            )?,
            MAX_WALLPAPER_BYTES,
        )?;
        self.wallpaper_gen = self.wallpaper_gen.wrapping_add(1);
        let dest = Path::new(config::SOCKET_DIR)
            .join(format!("wallpaper-{}.{extension}", self.wallpaper_gen));
        let temp =
            Path::new(config::SOCKET_DIR).join(format!(".wallpaper-{}.tmp", self.wallpaper_gen));
        if std::fs::write(&temp, &bytes).is_err() {
            let _ = std::fs::remove_file(&temp);
            return None;
        }
        if crystal_sys::fs::chown(&temp, greeter.uid, greeter.gid).is_err()
            || crystal_sys::fs::set_mode(&temp, 0o600).is_err()
            || std::fs::rename(&temp, &dest).is_err()
        {
            let _ = std::fs::remove_file(&temp);
            return None;
        }
        if let Some(previous) = self.staged_wallpaper.replace(dest.clone()) {
            let _ = std::fs::remove_file(previous);
        }
        Some(dest.to_string_lossy().into_owned())
    }

    /// Stages each login user's profile picture into `/run/crystal-greeter`
    /// owned by `greeter_user` (mode `0600`) so the unprivileged login screen
    /// can display it even when home directories (`0700`) or AccountsService
    /// user records are not readable by `greeter_user`.
    fn stage_avatars(&mut self) {
        let Ok(greeter) = crystal_sys::users::by_name(&self.config.greeter_user) else {
            return;
        };
        let people = config::people();
        self.avatar_gen = self.avatar_gen.wrapping_add(1);
        let generation = self.avatar_gen;
        let mut next = Vec::with_capacity(people.len());
        let reads = &mut self.reads;
        for (index, person) in people.iter().enumerate() {
            // Newest picture the user can read; an unreadable or broken
            // newer one falls back to the next.
            let staged = crystal_sys::users::by_name(&person.user)
                .ok()
                .and_then(|owner| {
                    crystal_config::avatar_candidates(&person.user, Some(&owner.home))
                        .iter()
                        .find_map(|source| {
                            read_png_bytes(
                                reads,
                                UserFile::Avatar,
                                source,
                                &owner,
                                MAX_AVATAR_BYTES,
                            )
                        })
                })
                .and_then(|bytes| {
                    let dest = Path::new(config::SOCKET_DIR)
                        .join(format!("avatar-{generation}-{index}.png"));
                    let temp = Path::new(config::SOCKET_DIR)
                        .join(format!(".avatar-{generation}-{index}.tmp"));
                    if std::fs::write(&temp, &bytes).is_err() {
                        let _ = std::fs::remove_file(&temp);
                        return None;
                    }
                    if crystal_sys::fs::chown(&temp, greeter.uid, greeter.gid).is_err()
                        || crystal_sys::fs::set_mode(&temp, 0o600).is_err()
                        || std::fs::rename(&temp, &dest).is_err()
                    {
                        let _ = std::fs::remove_file(&temp);
                        return None;
                    }
                    Some(dest)
                });
            next.push((person.user.clone(), staged));
        }
        let previous = std::mem::replace(&mut self.staged_avatars, next);
        for (_, path) in previous {
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Applies `selected_user`'s Crystal theme (wallpaper, accent, blur,
    /// night light, keyboard layout, and clock format) to the login screen's
    /// config so `crystal-comp` and `crystal-greeter --ui` match that user.
    fn apply_user_theme(&mut self, selected_user: Option<&str>) -> (String, bool) {
        let Ok(greeter) = crystal_sys::users::by_name(&self.config.greeter_user) else {
            return self.current_theme.clone();
        };
        let owner = selected_user.and_then(|name| crystal_sys::users::by_name(name).ok());
        let user_config = owner
            .as_ref()
            .and_then(|record| {
                let path = record.home.join(".config/crystal/config.json");
                read_user_file(
                    &mut self.reads,
                    UserFile::Config,
                    &path,
                    record,
                    MAX_USER_CONFIG_BYTES,
                )
            })
            .and_then(|bytes| crystal_config::Config::parse(&bytes).ok())
            .unwrap_or_default();
        let user_home = owner.as_ref().map(|record| record.home.as_path());

        let now = crystal_sys::time::local_time();
        let effective = user_config.effective_wallpaper(now);
        let wallpaper = if crystal_config::WallpaperPreset::parse(effective).is_some() {
            self.remove_staged_wallpaper();
            effective.to_owned()
        } else {
            let source = expand_user_path(effective, user_home);
            let staged = owner
                .as_ref()
                .and_then(|owner| self.stage_wallpaper(&source, owner, &greeter));
            match staged {
                Some(staged) => staged,
                None => {
                    self.remove_staged_wallpaper();
                    crystal_config::Config::default().wallpaper
                }
            }
        };

        let greeter_cfg = greeter_config_for_user(
            &user_config,
            wallpaper.clone(),
            crystal_config::system_keyboard(),
        );
        let clock_24h = greeter_cfg.preference("clock_24h", "on") == "on";
        write_greeter_config(&greeter, &greeter_cfg);
        self.greeter_config = greeter_cfg;
        self.current_theme = (wallpaper, clock_24h);
        self.current_theme.clone()
    }

    fn start_greeter(&mut self, vt: u16, back_to: Option<u16>) -> io::Result<()> {
        let initial = self.initial_selected_user();
        self.apply_user_theme(initial.as_deref());
        self.stage_avatars();
        let (child, exit, mut worker_stream) = self.spawn_worker()?;
        let vtnr = vt.to_string();
        let home_dir = self.crystal_home().to_string_lossy().into_owned();
        if let Err(error) = wire::send(
            &mut worker_stream,
            &["greeter", &self.config.greeter_user, &vtnr, &home_dir],
        )
        .and_then(|()| worker_stream.set_nonblocking(true))
        {
            self.retire(child, exit, Duration::ZERO);
            return Err(error);
        }
        // The worker answers once its PAM session is open; that is read
        // from the poll loop (`greeter_worker_events`).
        self.greeter = Some(Greeter {
            vt,
            child,
            exit,
            worker: worker_stream,
            reader: wire::Reader::default(),
            phase: Phase::Starting,
            back_to,
            client: None,
        });
        Ok(())
    }

    fn greeter_worker_events(&mut self) {
        let Some(greeter) = self.greeter.as_mut() else {
            return;
        };
        let read = greeter.reader.read(&mut greeter.worker);
        let vt = greeter.vt;
        let (messages, closed) = match read {
            Ok(pair) => pair,
            Err(_) => (Vec::new(), true),
        };
        for message in messages {
            match message.first().map(String::as_str) {
                Some("started") => {
                    log(format_args!("login screen on VT {vt}"));
                    greeter.phase = Phase::Started;
                    self.restart_at = None;
                    return;
                }
                Some("error") => {
                    let reason = message
                        .get(1)
                        .map_or("greeter worker failed", String::as_str);
                    log(format_args!("cannot open the login screen: {reason}"));
                    greeter.phase = Phase::Failed;
                    return;
                }
                _ => {}
            }
        }
        // Its exit (`reap`) schedules another try.
        if closed {
            greeter.phase = Phase::Failed;
        }
    }

    /// Starts the login screen, trying again later if it does not start:
    /// nothing else would bring back a seat with no session on it.
    fn open_greeter(&mut self, vt: u16, back_to: Option<u16>) {
        if let Err(error) = self.start_greeter(vt, back_to) {
            log(format_args!("cannot open the login screen: {error}"));
            self.schedule_greeter(vt, back_to);
        }
    }

    /// Starts the login screen after the next restart back-off.
    fn schedule_greeter(&mut self, vt: u16, back_to: Option<u16>) {
        let delay = RESTART_DELAYS[self.restarts.min(RESTART_DELAYS.len() - 1)];
        self.restarts += 1;
        self.restart_at = Some((Instant::now() + Duration::from_secs(delay), vt, back_to));
    }

    fn stop_greeter(&mut self) {
        self.cancel_login();
        self.cancel_fingerprint();
        if let Some(mut greeter) = self.greeter.take() {
            let _ = wire::send(&mut greeter.worker, &["stop"]);
            drop(greeter.worker);
            if !wait_bounded(&mut greeter.child, &greeter.exit, GREETER_STOP_TIMEOUT) {
                let _ = greeter.child.kill();
                let _ = wait_bounded(&mut greeter.child, &greeter.exit, Duration::from_secs(1));
            }
            let _ = session::release_tty(&tty(greeter.vt));
        }
        self.remove_staged_wallpaper();
        self.remove_staged_avatars();
    }

    /// Starts waiting for `user`'s finger, replacing any earlier wait.
    fn start_fingerprint(&mut self, user: &str) {
        self.cancel_fingerprint();
        if !Path::new("/etc/pam.d")
            .join(worker::FINGERPRINT_SERVICE)
            .exists()
        {
            return;
        }
        let Ok((child, exit, mut stream)) = self.spawn_worker() else {
            return;
        };
        if wire::send(&mut stream, &["auth-fingerprint", user]).is_err()
            || stream.set_nonblocking(true).is_err()
        {
            self.retire(child, exit, Duration::ZERO);
            return;
        }
        self.fingerprint = Some(Login {
            user: user.to_owned(),
            session: self
                .chosen_session
                .clone()
                .or_else(|| self.state.session_of(user).map(str::to_owned))
                .unwrap_or_default(),
            child,
            exit,
            stream,
            reader: wire::Reader::default(),
        });
    }

    /// The worker is blocked in `pam_fprintd` and reads nothing until it
    /// times out, so it is killed.
    fn cancel_fingerprint(&mut self) {
        if let Some(login) = self.fingerprint.take() {
            self.retire(login.child, login.exit, Duration::ZERO);
        }
    }

    /// Reaps a worker that is done or no longer wanted from the poll loop,
    /// killing it after `grace`, so the daemon never waits on it here.
    fn retire(&mut self, mut child: Child, exit: OwnedFd, grace: Duration) {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        let killed = grace.is_zero();
        if killed {
            let _ = child.kill();
        }
        self.dying.push(Dying {
            child,
            exit,
            kill_at: Instant::now() + grace,
            killed,
        });
    }

    /// Ends a login worker that authenticated but starts no session: it
    /// exits once told to cancel.
    fn dismiss(&mut self, mut login: Login) {
        let _ = wire::send(&mut login.stream, &["cancel"]);
        drop(login.stream);
        self.retire(login.child, login.exit, CANCEL_KILL_DELAY);
    }

    fn fingerprint_events(&mut self) {
        let read = self
            .fingerprint
            .as_mut()
            .map(|login| login.reader.read(&mut login.stream));
        let (messages, closed) = match read {
            Some(Ok(pair)) => pair,
            Some(Err(_)) => {
                self.cancel_fingerprint();
                return;
            }
            None => return,
        };
        for message in messages {
            let fields: Vec<&str> = message.iter().map(String::as_str).collect();
            match fields.as_slice() {
                // A fingerprint stack has nothing to type: decline.
                ["prompt", ..] => {
                    if let Some(login) = &mut self.fingerprint {
                        let _ = wire::send(&mut login.stream, &["decline"]);
                    }
                }
                // "Place your finger on the reader", unless a password
                // check is talking.
                ["info" | "error", text] if self.login.is_none() => self.send(&["info", text]),
                ["failed", _] => {
                    self.cancel_fingerprint();
                    return;
                }
                ["authenticated", account @ ..] => {
                    self.cancel_login();
                    if let Some(mut login) = self.fingerprint.take() {
                        settle_account(&mut login, account.first().copied());
                        self.finish_login(login);
                    }
                    return;
                }
                _ => {}
            }
        }
        if closed {
            self.cancel_fingerprint();
        }
    }

    fn cancel_login(&mut self) {
        if let Some(login) = self.login.take() {
            self.dismiss(login);
        }
    }

    fn start_autologin_session(
        &mut self,
        user: &str,
        session: &Session,
        vt: u16,
    ) -> Result<(), String> {
        let (child, exit, mut worker_stream) = self.spawn_worker().map_err(|e| e.to_string())?;
        let vtnr = vt.to_string();
        let mut fields: Vec<&str> = vec![
            "autologin",
            user,
            &vtnr,
            &session.id,
            &session.desktop_names,
        ];
        fields.extend(session.exec.iter().map(String::as_str));
        if let Err(error) = wire::send(&mut worker_stream, &fields)
            .and_then(|()| worker_stream.set_nonblocking(true))
        {
            self.retire(child, exit, Duration::ZERO);
            return Err(error.to_string());
        }
        self.starting.push(Starting {
            user: user.to_owned(),
            vt,
            session: session.id.clone(),
            child,
            exit,
            stream: worker_stream,
            reader: wire::Reader::default(),
            deadline: Instant::now() + START_TIMEOUT,
        });
        Ok(())
    }

    /// Hears from the workers starting sessions: each either runs, or
    /// fails and the login screen comes back on its VT.
    fn starting_events(&mut self) {
        let mut index = 0;
        while index < self.starting.len() {
            let outcome = self.starting[index].poll();
            if matches!(outcome, Started::Waiting) {
                index += 1;
                continue;
            }
            let starting = self.starting.swap_remove(index);
            match outcome {
                Started::Waiting => {}
                Started::Running(name) => {
                    let Ok(record) = crystal_sys::users::by_name(&name) else {
                        // Not resolvable now: no `switch` from it is honoured.
                        log(format_args!("{name} logged in but cannot be looked up"));
                        self.run_session(starting, name, u32::MAX);
                        continue;
                    };
                    self.run_session(starting, name, record.uid);
                }
                Started::Failed(error) => {
                    log(format_args!(
                        "cannot start {}'s session: {error}",
                        starting.user
                    ));
                    let vt = starting.vt;
                    drop(starting.stream);
                    // A worker past its deadline is stuck in PAM: killed.
                    let grace = if Instant::now() >= starting.deadline {
                        Duration::ZERO
                    } else {
                        CANCEL_KILL_DELAY
                    };
                    self.retire(starting.child, starting.exit, grace);
                    // The worker may have handed the VT over already.
                    let _ = session::release_tty(&tty(vt));
                    match &self.greeter {
                        Some(greeter) => {
                            let _ = session::activate_vt(greeter.vt);
                        }
                        None => self.open_greeter(vt, None),
                    }
                }
            }
        }
    }

    fn run_session(&mut self, starting: Starting, user: String, uid: u32) {
        log(format_args!(
            "{user} logged in on VT {} ({})",
            starting.vt, starting.session
        ));
        self.sessions.push(Running {
            user,
            uid,
            vt: starting.vt,
            child: starting.child,
            exit: starting.exit,
            _worker: starting.stream,
        });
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
        match self.start_autologin_session(&user, &session, self.config.vt) {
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

    fn send_theme(&mut self, wallpaper: &str, clock_24h: bool) {
        self.send(&["theme", wallpaper, if clock_24h { "1" } else { "0" }]);
    }

    fn send_avatars(&mut self) {
        let avatars: Vec<(String, String)> = self
            .staged_avatars
            .iter()
            .map(|(user, path)| {
                let path = path
                    .as_deref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (user.clone(), path)
            })
            .collect();
        for (user, path) in avatars {
            self.send(&["avatar", &user, &path]);
        }
    }

    fn send_prefs(&mut self) {
        let layout = self.greeter_config.keyboard_layout.clone();
        let contrast = if self.greeter_config.preference("contrast", "off") == "on" {
            "1"
        } else {
            "0"
        };
        let bold = if self.greeter_config.preference("bold_text", "off") == "on" {
            "1"
        } else {
            "0"
        };
        let reader = if self.greeter_config.accessibility.screen_reader {
            "1"
        } else {
            "0"
        };
        self.send(&["prefs", &layout, contrast, bold, reader]);
    }

    fn save_greeter_config(&self) {
        if let Ok(greeter) = crystal_sys::users::by_name(&self.config.greeter_user) {
            write_greeter_config(&greeter, &self.greeter_config);
        }
    }

    fn toggle_wifi(&self) {
        use crystal_sys::rfkill::{RadioKind, Rfkill};
        if let Ok(mut rfkill) = Rfkill::open() {
            let _ = rfkill.read();
            let blocked = rfkill
                .radios()
                .iter()
                .filter(|r| r.kind == RadioKind::Wlan)
                .any(|r| r.soft_blocked);
            let _ = rfkill.set_blocked(Some(RadioKind::Wlan), !blocked);
        }
    }

    fn join_wifi(&mut self, ssid: &str, password: &str) {
        if self.wifi_join.is_some() {
            self.send(&["setup-wifi", "fail", "Wait a moment, then try again."]);
            return;
        }
        let failed = format!("Could not connect to {ssid}");
        let Ok(mut child) = setup::spawn_join(ssid, password) else {
            self.send(&["setup-wifi", "fail", &failed]);
            return;
        };
        match crystal_sys::process::exit_notifier(&child) {
            Ok(exit) => {
                self.wifi_join = Some(WifiJoin {
                    child,
                    exit,
                    ssid: ssid.to_owned(),
                    deadline: Instant::now() + setup::JOIN_DEADLINE,
                });
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                self.send(&["setup-wifi", "fail", &failed]);
            }
        }
    }

    /// Answers the login screen once `nmcli` exits or overstays.
    fn wifi_events(&mut self) {
        let Some(join) = &mut self.wifi_join else {
            return;
        };
        let joined = match join.child.try_wait() {
            Ok(Some(status)) => status.success(),
            Ok(None) if Instant::now() < join.deadline => return,
            _ => false,
        };
        let Some(join) = self.wifi_join.take() else {
            return;
        };
        let ssid = join.ssid;
        // Killed and reaped if it overstayed.
        self.retire(join.child, join.exit, Duration::ZERO);
        if joined {
            self.send(&["setup-wifi", "ok", &ssid]);
        } else {
            self.send(&[
                "setup-wifi",
                "fail",
                &format!("Could not connect to {ssid}"),
            ]);
        }
    }

    fn run_secure_setup(&mut self, pin: &str) {
        if self.secure_setup.is_some() {
            self.send(&["setup-secure", "fail", "Wait a moment, then try again."]);
            return;
        }
        let mut child = match setup::spawn_secure_setup(pin) {
            Ok(child) => child,
            Err(err) => {
                self.send(&["setup-secure", "fail", &err.to_string()]);
                return;
            }
        };
        match crystal_sys::process::exit_notifier(&child) {
            Ok(exit) => {
                self.secure_setup = Some(SecureSetup {
                    child,
                    exit,
                    deadline: Instant::now() + setup::SECURE_DEADLINE,
                });
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                self.send(&["setup-secure", "fail", "Could not run crystal-secure-setup"]);
            }
        }
    }

    /// Answers the login screen once `crystal-secure-setup` exits or overstays.
    fn secure_setup_events(&mut self) {
        let Some(run) = &mut self.secure_setup else {
            return;
        };
        let done = match run.child.try_wait() {
            Ok(Some(status)) => Some(status.success()),
            Ok(None) if Instant::now() < run.deadline => return,
            _ => None,
        };
        let Some(mut run) = self.secure_setup.take() else {
            return;
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        if let Some(out) = run.child.stdout.take() {
            use std::io::Read;
            let _ = out.take(64 * 1024).read_to_end(&mut stdout);
        }
        if let Some(err) = run.child.stderr.take() {
            use std::io::Read;
            let _ = err.take(64 * 1024).read_to_end(&mut stderr);
        }
        self.retire(run.child, run.exit, Duration::ZERO);
        if done == Some(true) {
            let text = String::from_utf8_lossy(&stdout);
            let (key, pin_enrolled) = setup::parse_secure_setup_output(&text);
            self.send(&[
                "setup-secure",
                "ok",
                key.as_deref().unwrap_or(""),
                if pin_enrolled { "1" } else { "0" },
            ]);
        } else {
            let reason = String::from_utf8_lossy(&stderr).trim().to_owned();
            let reason = if reason.is_empty() {
                "Could not enroll the recovery key".to_owned()
            } else {
                reason.chars().take(200).collect()
            };
            self.send(&["setup-secure", "fail", &reason]);
        }
    }

    /// First-run setup is offered only while no person's account exists
    /// and the setup has not finished.
    fn setup_needed(&self) -> bool {
        setup::needed(config::people().len())
    }

    fn hello(&mut self) {
        let switching = self.greeter.as_ref().is_some_and(|g| g.back_to.is_some());
        let mode = if switching {
            "switch"
        } else if self.setup_needed() {
            "setup"
        } else {
            "login"
        };
        self.send(&["mode", mode]);
        if let Some(user) = self.state.last_user.clone() {
            let session = self.state.session_of(&user).unwrap_or("").to_owned();
            self.send(&["last", &user, &session]);
        }
        let active: Vec<String> = self.sessions.iter().map(|s| s.user.clone()).collect();
        for user in active {
            self.send(&["active", &user]);
        }
        self.send_avatars();
        let (wallpaper, clock_24h) = self.current_theme.clone();
        self.send_theme(&wallpaper, clock_24h);
        self.send_prefs();
    }

    fn greeter_message(&mut self, message: wire::Fields) {
        let fields: Vec<&str> = message.iter().map(String::as_str).collect();
        match fields.as_slice() {
            [kind, ..] if kind.starts_with("setup-") => {
                if !self.setup_needed() {
                    log("ignored a setup request: the computer is set up");
                    return;
                }
                if let ["setup-wifi", ssid, password] = fields.as_slice() {
                    self.join_wifi(ssid, password);
                    return;
                }
                if let ["setup-secure", pin] = fields.as_slice() {
                    self.run_secure_setup(pin);
                    return;
                }
                let admin = self.crystal_home().join("crystal-admin");
                if let Some(reply) = setup::apply(&fields, &admin) {
                    let done = reply.first().is_some_and(|kind| kind == "setup-done");
                    let reply: Vec<&str> = reply.iter().map(String::as_str).collect();
                    self.send(&reply);
                    // The login screen lists the new account: its picture.
                    if done {
                        self.stage_avatars();
                        self.send_avatars();
                    }
                }
            }
            ["hello"] => {
                self.hello();
                if let Some(user) = self.state.last_user.clone() {
                    self.start_fingerprint(&user);
                }
            }
            ["session", id]
                if !id.is_empty()
                    && id.len() <= 128
                    && config::sessions().iter().any(|s| s.id == *id) =>
            {
                self.chosen_session = Some((*id).to_owned());
                if let Some(login) = &mut self.fingerprint {
                    login.session = (*id).to_owned();
                }
            }
            ["select", user] if config::valid_user(user) => {
                let (wallpaper, clock_24h) = self.apply_user_theme(Some(user));
                self.send_theme(&wallpaper, clock_24h);
                self.send_prefs();
                self.start_fingerprint(user);
            }
            ["layout", layout]
                if !layout.is_empty()
                    && layout.len() <= 32
                    && layout
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ',')) =>
            {
                self.greeter_config.keyboard_layout = (*layout).to_owned();
                self.greeter_config.keyboard_variant.clear();
                self.save_greeter_config();
                self.send_prefs();
            }
            ["a11y", key, value @ ("on" | "off")] => {
                match *key {
                    "contrast" => {
                        self.greeter_config
                            .preferences
                            .insert("contrast".into(), (*value).to_owned());
                    }
                    "bold" => {
                        self.greeter_config
                            .preferences
                            .insert("bold_text".into(), (*value).to_owned());
                    }
                    "screen_reader" => {
                        self.greeter_config.accessibility.screen_reader = *value == "on";
                    }
                    _ => return,
                }
                self.save_greeter_config();
                self.send_prefs();
            }
            ["wifi", "toggle"] => self.toggle_wifi(),
            // The session is remembered in the state file, so it must be one
            // installed (or none, for the first installed).
            ["login", user, session]
                if config::valid_user(user)
                    && (session.is_empty()
                        || session.len() <= 128
                            && config::sessions().iter().any(|s| s.id == *session)) =>
            {
                self.cancel_login();
                let Ok((child, exit, mut stream)) = self.spawn_worker() else {
                    self.send(&["failed", "Cannot start the login worker"]);
                    return;
                };
                if wire::send(&mut stream, &["auth", user]).is_err()
                    || stream.set_nonblocking(true).is_err()
                {
                    self.retire(child, exit, Duration::ZERO);
                    self.send(&["failed", "Cannot reach the login worker"]);
                    return;
                }
                self.login = Some(Login {
                    user: (*user).to_owned(),
                    session: (*session).to_owned(),
                    child,
                    exit,
                    stream,
                    reader: wire::Reader::default(),
                });
            }
            ["answer", text] => {
                if let Some(login) = &mut self.login {
                    let _ = wire::send(&mut login.stream, &["answer", text]);
                }
            }
            ["cancel"] => self.cancel_login(),
            ["back"] => {
                if let Some(vt) = self.greeter.as_ref().and_then(|g| g.back_to) {
                    self.stop_greeter();
                    let _ = session::activate_vt(vt);
                }
            }
            ["power", action @ ("poweroff" | "reboot" | "suspend")] => {
                let system_action = match *action {
                    "poweroff" => crystal_sys::power::SystemAction::PowerOff,
                    "reboot" => crystal_sys::power::SystemAction::Reboot,
                    _ => crystal_sys::power::SystemAction::Suspend,
                };
                // Prefer logind/elogind over D-Bus so we never require `systemctl`;
                // fall back to direct sysfs / standard power commands if no login1
                // service is running.
                if let Err(dbus_err) =
                    crystal_ui::dbus::system::login_power(system_action, Duration::from_secs(3))
                {
                    log(format!(
                        "login1 D-Bus {action} unavailable ({dbus_err}); falling back to system power"
                    ));
                    match crystal_sys::power::perform(system_action) {
                        Ok(Some(child)) => self.power.push(child),
                        Ok(None) => {}
                        Err(err) => log(format!("power {action} failed: {err}")),
                    }
                }
            }
            _ => {}
        }
    }

    fn login_events(&mut self) {
        let read = self
            .login
            .as_mut()
            .map(|login| login.reader.read(&mut login.stream));
        let (messages, closed) = match read {
            Some(Ok(pair)) => pair,
            Some(Err(_)) => {
                self.cancel_login();
                self.send(&["failed", "Login worker failed"]);
                return;
            }
            None => return,
        };
        for message in messages {
            let fields: Vec<&str> = message.iter().map(String::as_str).collect();
            match fields.as_slice() {
                ["prompt", kind, text] => self.send(&["prompt", kind, text]),
                ["info", text] => self.send(&["info", text]),
                ["error", text] => self.send(&["error", text]),
                ["failed", reason] => {
                    if let Some(login) = self.login.take() {
                        let user = login.user.clone();
                        // It exits after saying so.
                        self.retire(login.child, login.exit, CANCEL_KILL_DELAY);
                        // The reader may have timed out meanwhile: offer it again.
                        if self.fingerprint.is_none() {
                            self.start_fingerprint(&user);
                        }
                    }
                    self.send(&["failed", reason]);
                    return;
                }
                ["authenticated", account @ ..] => {
                    if let Some(mut login) = self.login.take() {
                        settle_account(&mut login, account.first().copied());
                        self.finish_login(login);
                    }
                    return;
                }
                _ => {}
            }
        }
        if closed && let Some(login) = self.login.take() {
            self.retire(login.child, login.exit, CANCEL_KILL_DELAY);
            self.send(&["failed", "Login worker exited unexpectedly"]);
        }
    }

    fn finish_login(&mut self, mut login: Login) {
        if let Some(vt) = self
            .sessions
            .iter()
            .find(|s| s.user == login.user)
            .map(|s| s.vt)
        {
            // Already logged in: cancel the new PAM handle and return to that VT.
            self.dismiss(login);
            self.send(&["success"]);
            self.stop_greeter();
            let _ = session::activate_vt(vt);
            return;
        }
        let Some(session) = self.find_session(&login.session) else {
            self.dismiss(login);
            self.send(&["failed", "No session is installed to start"]);
            return;
        };
        // What is saved is an installed session's ID, never the text the
        // login screen sent.
        self.state.remember(&login.user, &session.id);
        self.state.save();
        self.send(&["success"]);
        let vt = self.greeter.as_ref().map_or(self.config.vt, |g| g.vt);
        self.stop_greeter();
        let vtnr = vt.to_string();
        let mut fields: Vec<&str> = vec!["start", &vtnr, &session.id, &session.desktop_names];
        fields.extend(session.exec.iter().map(String::as_str));
        // The worker's answer comes from the poll loop (`starting_events`).
        if let Err(error) = wire::send(&mut login.stream, &fields) {
            log(format_args!(
                "cannot start {}'s session: {error}",
                login.user
            ));
            drop(login.stream);
            self.retire(login.child, login.exit, Duration::ZERO);
            self.open_greeter(vt, None);
            return;
        }
        self.starting.push(Starting {
            user: login.user,
            vt,
            session: session.id,
            child: login.child,
            exit: login.exit,
            stream: login.stream,
            reader: login.reader,
            deadline: Instant::now() + START_TIMEOUT,
        });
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
            self.stage_avatars();
            self.send_avatars();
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
        self.reads.stuck.reap();
        // The login screen.
        let greeter_vt = self.greeter.as_mut().and_then(|greeter| {
            (!matches!(greeter.child.try_wait(), Ok(None))).then_some(greeter.vt)
        });
        if let Some(vt) = greeter_vt {
            let back_to = self.greeter.as_ref().and_then(|g| g.back_to);
            self.cancel_login();
            self.cancel_fingerprint();
            if let Some(greeter) = self.greeter.take() {
                let _ = session::release_tty(&tty(greeter.vt));
            }
            self.remove_staged_wallpaper();
            self.remove_staged_avatars();
            log("the login screen exited");
            self.schedule_greeter(vt, back_to);
        }
        // In-flight login worker exited unexpectedly.
        if let Some(login) = &mut self.login
            && !matches!(login.child.try_wait(), Ok(None))
        {
            self.login = None;
            self.send(&["failed", "Login worker exited unexpectedly"]);
        }
        if let Some(login) = &mut self.fingerprint
            && !matches!(login.child.try_wait(), Ok(None))
        {
            self.fingerprint = None;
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
            if !self.sessions.iter().any(|s| s.user == user) {
                self.send(&["inactive", &user]);
            }
            self.restarts = 0;
            match &self.greeter {
                Some(greeter) => {
                    let _ = session::activate_vt(greeter.vt);
                }
                None => self.open_greeter(vt, None),
            }
        }
        self.power
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        let now = Instant::now();
        self.dying.retain_mut(|dying| {
            if !matches!(dying.child.try_wait(), Ok(None)) {
                return false;
            }
            if !dying.killed && now >= dying.kill_at {
                let _ = dying.child.kill();
                dying.killed = true;
                return matches!(dying.child.try_wait(), Ok(None));
            }
            true
        });
    }

    pub fn run(mut self) -> io::Result<()> {
        if !self.autologin() {
            self.start_greeter(self.config.vt, None)?;
        }
        loop {
            let now = Instant::now();
            let restart_wait = self
                .restart_at
                .map(|(at, _, _)| at.saturating_duration_since(now));
            let dying_wait = self
                .dying
                .iter()
                .filter(|d| !d.killed)
                .map(|d| d.kill_at.saturating_duration_since(now))
                .min();
            let starting_wait = self
                .starting
                .iter()
                .map(|s| s.deadline.saturating_duration_since(now))
                .min();
            let wifi_wait = self
                .wifi_join
                .as_ref()
                .map(|j| j.deadline.saturating_duration_since(now));
            let secure_wait = self
                .secure_setup
                .as_ref()
                .map(|s| s.deadline.saturating_duration_since(now));
            let timeout = [
                restart_wait,
                dying_wait,
                starting_wait,
                wifi_wait,
                secure_wait,
            ]
            .into_iter()
            .flatten()
            .min();
            let mut fds = vec![PollFd::readable(self.listener.as_fd())];
            let mut kinds = vec![0usize];
            if let Some(greeter) = &self.greeter {
                fds.push(PollFd::readable(greeter.exit.as_fd()));
                kinds.push(1);
                if greeter.phase == Phase::Starting {
                    fds.push(PollFd::readable(greeter.worker.as_fd()));
                    kinds.push(6);
                }
                if let Some(client) = &greeter.client {
                    fds.push(PollFd::readable(client.stream.as_fd()));
                    kinds.push(2);
                }
            }
            if let Some(login) = &self.login {
                fds.push(PollFd::readable(login.stream.as_fd()));
                kinds.push(3);
                fds.push(PollFd::readable(login.exit.as_fd()));
                kinds.push(1);
            }
            if let Some(login) = &self.fingerprint {
                fds.push(PollFd::readable(login.stream.as_fd()));
                kinds.push(5);
                fds.push(PollFd::readable(login.exit.as_fd()));
                kinds.push(1);
            }
            for running in &self.sessions {
                fds.push(PollFd::readable(running.exit.as_fd()));
                kinds.push(1);
            }
            for starting in &self.starting {
                fds.push(PollFd::readable(starting.stream.as_fd()));
                kinds.push(7);
                fds.push(PollFd::readable(starting.exit.as_fd()));
                kinds.push(7);
            }
            if let Some(join) = &self.wifi_join {
                fds.push(PollFd::readable(join.exit.as_fd()));
                kinds.push(8);
            }
            if let Some(run) = &self.secure_setup {
                fds.push(PollFd::readable(run.exit.as_fd()));
                kinds.push(9);
            }
            for dying in &self.dying {
                if fds.len() < crystal_sys::poll::MAX_FDS {
                    fds.push(PollFd::readable(dying.exit.as_fd()));
                    kinds.push(1);
                }
            }
            for exit in self.reads.stuck.fds() {
                if fds.len() < crystal_sys::poll::MAX_FDS {
                    fds.push(PollFd::readable(exit));
                    kinds.push(1);
                }
            }
            for client in &self.controls {
                if fds.len() < crystal_sys::poll::MAX_FDS {
                    fds.push(PollFd::readable(client.stream.as_fd()));
                    kinds.push(4);
                }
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
                if self.greeter.is_none() {
                    self.open_greeter(vt, back_to);
                }
            }
            if ready.contains(&0) {
                self.accept();
            }
            if ready.contains(&6) {
                self.greeter_worker_events();
            }
            if ready.contains(&7) || self.starting.iter().any(|s| Instant::now() >= s.deadline) {
                self.starting_events();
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
            if ready.contains(&8)
                || self
                    .wifi_join
                    .as_ref()
                    .is_some_and(|j| Instant::now() >= j.deadline)
            {
                self.wifi_events();
            }
            if ready.contains(&9)
                || self
                    .secure_setup
                    .as_ref()
                    .is_some_and(|s| Instant::now() >= s.deadline)
            {
                self.secure_setup_events();
            }
            if ready.contains(&3) {
                self.login_events();
            }
            if ready.contains(&5) {
                self.fingerprint_events();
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
            if ready.contains(&1)
                || self
                    .dying
                    .iter()
                    .any(|d| !d.killed && Instant::now() >= d.kill_at)
            {
                self.reap();
            }
        }
    }
}

/// Takes the account PAM settled on (`PAM_USER`, which a module may map
/// from the name typed) as the login's user.
fn settle_account(login: &mut Login, account: Option<&str>) {
    if let Some(account) = account.filter(|name| config::valid_user(name)) {
        account.clone_into(&mut login.user);
    }
}

/// What a user's file is for, so a stalled picture does not stop the
/// daemon reading that user's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserFile {
    Avatar,
    Wallpaper,
    Config,
}

/// The daemon's reads of users' files.
#[derive(Default)]
struct UserReads {
    /// Kinds of file whose read was slow or missed the deadline (a FIFO, a
    /// stalled NFS or FUSE server), skipped for `STALL_BACKOFF` so repeated
    /// `switch` requests cannot keep the daemon waiting. At most one entry
    /// per account and kind.
    stalled: Vec<Stall>,
    /// Readers that did not exit even when killed; polled and reaped with
    /// the other children.
    stuck: crystal_sys::fs::StuckReads,
}

/// A user file kind whose read stalled, and when.
struct Stall {
    uid: u32,
    kind: UserFile,
    at: Instant,
}

/// How long a user file kind is skipped after its read stalled.
const STALL_BACKOFF: Duration = Duration::from_secs(10 * 60);
/// A read taking this long counts as stalled even when it finishes.
const SLOW_READ: Duration = Duration::from_secs(1);

/// Reads a file of `owner`'s as root without trusting the path: only with
/// `owner`'s access rights (a symbolic link to a file `owner` cannot read is
/// refused) and under a deadline. A read that takes `SLOW_READ` or longer
/// skips that user's `kind` of file for `STALL_BACKOFF`, so each user can
/// hold the daemon for at most one deadline per kind in that time.
fn read_user_file(
    reads: &mut UserReads,
    kind: UserFile,
    source: &Path,
    owner: &User,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let UserReads { stalled, stuck } = reads;
    let now = Instant::now();
    stalled.retain(|stall| now.duration_since(stall.at) < STALL_BACKOFF);
    if stalled
        .iter()
        .any(|stall| stall.uid == owner.uid && stall.kind == kind)
    {
        return None;
    }
    let result = crystal_sys::fs::read_as_user(source, owner, max_bytes, stuck);
    // A read that only just beats the deadline stalls the daemon nearly as
    // long as one that misses it, so both back off.
    let slow = now.elapsed() >= SLOW_READ;
    if slow
        || result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::TimedOut)
    {
        log(format_args!("reading {} stalled", source.display()));
        stalled.push(Stall {
            uid: owner.uid,
            kind,
            at: now,
        });
    }
    result.ok()
}

fn read_png_bytes(
    reads: &mut UserReads,
    kind: UserFile,
    source: &Path,
    owner: &User,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    png_bytes(
        read_user_file(reads, kind, source, owner, max_bytes)?,
        max_bytes,
    )
}

fn png_bytes(bytes: Vec<u8>, max_bytes: u64) -> Option<Vec<u8>> {
    (!bytes.is_empty() && bytes.len() as u64 <= max_bytes && bytes.starts_with(PNG_SIGNATURE))
        .then_some(bytes)
}

/// `bytes` when they are a picture file Crystal reads, of at most `max_bytes`,
/// with the extension the staged copy gets (the configuration accepts a
/// wallpaper by its extension; the decoders go by the content).
fn wallpaper_bytes(bytes: Vec<u8>, max_bytes: u64) -> Option<(Vec<u8>, &'static str)> {
    if bytes.len() as u64 > max_bytes {
        return None;
    }
    let extension = crystal_image::PictureFormat::sniff(&bytes, None)?.extension()?;
    Some((bytes, extension))
}

/// Resolves `~/` and relative paths against the user's home, where their
/// session starts.
fn expand_user_path(value: &str, home: Option<&Path>) -> PathBuf {
    let relative = value.strip_prefix("~/").unwrap_or(value);
    match home {
        Some(home) if Path::new(relative).is_relative() => home.join(relative),
        _ => PathBuf::from(value),
    }
}

/// Builds the greeter's Crystal config from the selected user's visual,
/// color, and keyboard preferences, falling back to the system keyboard.
fn greeter_config_for_user(
    user_config: &crystal_config::Config,
    wallpaper: String,
    system_keyboard: Option<crystal_config::SystemKeyboard>,
) -> crystal_config::Config {
    let mut cfg = crystal_config::Config {
        wallpaper,
        accent: user_config.accent.clone(),
        blur: user_config.blur,
        animations: false,
        accessibility: user_config.accessibility,
        ..crystal_config::Config::default()
    };
    if !user_config.keyboard_layout.is_empty() {
        cfg.keyboard_layout = user_config.keyboard_layout.clone();
        cfg.keyboard_variant = user_config.keyboard_variant.clone();
        cfg.keyboard_options = user_config.keyboard_options.clone();
        cfg.keyboard_model = user_config.keyboard_model.clone();
    } else if let Some(layout) = system_keyboard {
        cfg.keyboard_layout = layout.layout;
        cfg.keyboard_variant = layout.variant;
        cfg.keyboard_options = layout.options;
        cfg.keyboard_model = layout.model;
    }
    for key in [
        "clock_24h",
        "contrast",
        "bold_text",
        "display_scale",
        "main_display",
        "night_light",
        "night_light_warmth",
        "night_light_schedule",
        "night_light_from",
        "night_light_until",
    ] {
        if let Some(value) = user_config.preferences.get(key) {
            cfg.preferences.insert(key.to_owned(), value.clone());
        }
    }
    // Each display's own scale, and where it stands.
    for (key, value) in &user_config.preferences {
        if key.starts_with("display_scale:") || key.starts_with("display_position:") {
            cfg.preferences.insert(key.clone(), value.clone());
        }
    }
    cfg
}

/// Waits for `child` to exit up to `timeout`, returning whether it was reaped.
fn wait_bounded(child: &mut Child, exit: &OwnedFd, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !matches!(child.try_wait(), Ok(None)) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let mut fds = [PollFd::readable(exit.as_fd())];
        if crystal_sys::poll::wait(&mut fds, Some(remaining)).is_err() {
            return !matches!(child.try_wait(), Ok(None));
        }
    }
}

/// Atomically stages `config` under root-owned `/run/crystal-greeter/config/crystal/config.json`
/// (matched by `XDG_CONFIG_HOME` in the greeter worker), setting `greeter` ownership and mode
/// `0600` before rename so `crystal-comp` can read it without the daemon ever writing into
/// `greeter`'s home directory.
fn write_greeter_config(greeter: &User, config: &crystal_config::Config) {
    let config_home = Path::new(config::GREETER_CONFIG_HOME);
    let dir = config_home.join("crystal");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for folder in [config_home, &dir] {
        let _ = crystal_sys::fs::set_mode(folder, 0o755);
    }
    let Ok(bytes) = config.to_pretty_json() else {
        return;
    };
    let path = dir.join("config.json");
    let temp = dir.join(format!(".config.json.{}.tmp", std::process::id()));
    if std::fs::write(&temp, bytes).is_err() {
        let _ = std::fs::remove_file(&temp);
        return;
    }
    if crystal_sys::fs::chown(&temp, greeter.uid, greeter.gid).is_err()
        || crystal_sys::fs::set_mode(&temp, 0o600).is_err()
        || std::fs::rename(&temp, &path).is_err()
    {
        let _ = std::fs::remove_file(&temp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_user_theme_and_preferences_into_greeter_config() {
        let mut user = crystal_config::Config {
            accent: "#7b5cff".into(),
            blur: 42,
            keyboard_layout: "gb".into(),
            ..crystal_config::Config::default()
        };
        user.preferences.insert("clock_24h".into(), "off".into());
        user.preferences.insert("night_light".into(), "on".into());
        user.preferences
            .insert("default_browser".into(), "brave-origin".into());

        let greeter = greeter_config_for_user(&user, "midnight".into(), None);
        assert_eq!(greeter.wallpaper, "midnight");
        assert_eq!(greeter.accent, "#7b5cff");
        assert_eq!(greeter.blur, 42);
        assert!(!greeter.animations);
        assert_eq!(greeter.keyboard_layout, "gb");
        assert_eq!(greeter.preference("clock_24h", "on"), "off");
        assert_eq!(greeter.preference("night_light", "off"), "on");
        assert!(!greeter.preferences.contains_key("default_browser"));
    }

    #[test]
    fn the_login_screen_is_on_the_users_main_display() {
        let mut user = crystal_config::Config::default();
        for (key, value) in [
            ("main_display", "HDMI-A-1"),
            ("display_scale:HDMI-A-1", "200%"),
        ] {
            user.preferences.insert(key.into(), value.into());
        }
        let greeter = greeter_config_for_user(&user, "midnight".into(), None);
        assert_eq!(greeter.main_display(), Some("HDMI-A-1"));
        let scale = greeter.display_preference("display_scale", "HDMI-A-1", true);
        assert_eq!(scale, Some("200%"));
    }

    #[test]
    fn expands_tilde_against_selected_user_home() {
        assert_eq!(
            expand_user_path("~/Pictures/wall.png", Some(Path::new("/home/ada"))),
            PathBuf::from("/home/ada/Pictures/wall.png")
        );
        assert_eq!(
            expand_user_path("/usr/share/wall.png", Some(Path::new("/home/ada"))),
            PathBuf::from("/usr/share/wall.png")
        );
        assert_eq!(
            expand_user_path("Pictures/wall.png", Some(Path::new("/home/ada"))),
            PathBuf::from("/home/ada/Pictures/wall.png")
        );
    }

    #[test]
    fn validates_staged_png_bytes() {
        let mut png_data = PNG_SIGNATURE.to_vec();
        png_data.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(png_bytes(png_data.clone(), 64), Some(png_data.clone()));
        assert_eq!(png_bytes(png_data, 4), None);
        assert_eq!(png_bytes(b"not a png".to_vec(), 64), None);
        assert_eq!(png_bytes(Vec::new(), 64), None);
    }

    #[test]
    fn stages_every_wallpaper_format() {
        let mut png_data = PNG_SIGNATURE.to_vec();
        png_data.push(0);
        assert_eq!(wallpaper_bytes(png_data.clone(), 64).unwrap().1, "png");
        assert_eq!(wallpaper_bytes(png_data, 4), None);
        let jpeg = vec![0xff, 0xd8, 0xff, 0xe0];
        assert_eq!(wallpaper_bytes(jpeg, 64).unwrap().1, "jpg");
        let mut bmp = b"BM".to_vec();
        bmp.resize(54, 0);
        assert_eq!(wallpaper_bytes(bmp, 64).unwrap().1, "bmp");
        assert_eq!(wallpaper_bytes(b"BM".to_vec(), 64), None);
        let gif = b"GIF89a".to_vec();
        assert_eq!(wallpaper_bytes(gif, 64).unwrap().1, "gif");
        assert_eq!(wallpaper_bytes(b"<svg/>".to_vec(), 64).unwrap().1, "svg");
        assert_eq!(wallpaper_bytes(vec![0xff, 0x0a], 64).unwrap().1, "jxl");
        assert_eq!(wallpaper_bytes(b"plain text".to_vec(), 64), None);
    }
}
