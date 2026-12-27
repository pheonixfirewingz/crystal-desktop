//! The accessibility broker (`plan/accessibility_agent_spec.md`, "Compositor
//! broker"): the only path between the two trusted consumers (screen reader,
//! agent) and the apps that export semantic trees over
//! `crystal_a11y_provider_v1`.
//!
//! [`A11yHub`] is shared by every client thread of the inner server. It holds
//! no semantic state beyond what policy needs: compositor-assigned window ids,
//! subscription counts, pending request serials (bounded per consumer and per
//! consumer and app, each with a deadline), and per consumer a bounded table
//! of the actions the latest delivered snapshot of a window allows, with that
//! snapshot's generation. Policy (I6) is checked on every consumer request
//! and again on every provider answer. Snapshots are read from sealed memfds
//! with positioned I/O, decoded, sanitised, and re-encoded into a fresh
//! sealed memfd ([`rebuild`]); the app's descriptor is never forwarded.

use crate::inner::{SurfaceKind, SurfaceSnapshot};
use crystal_config::AssistantSettings;
use crystal_wayland::a11y::{
    self as codec, Action, ActionFlags, MAX_SNAPSHOT_BYTES, MAX_STRING_BYTES, SanitizePolicy,
    StateFlags,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Screen reader commands one reader may have queued; more are dropped.
pub const MAX_QUEUED_COMMANDS: usize = 32;
/// Requests one consumer may have waiting on apps; more are answered `busy`.
pub const MAX_PENDING: usize = 16;
/// Requests one consumer may have waiting on one app, under
/// [`MAX_PENDING`], so a single app that never answers cannot starve the
/// consumer's requests to every other app.
pub const MAX_PENDING_PER_APP: usize = 4;
/// How long an app has to answer a snapshot or perform request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// Windows per consumer whose latest snapshot's action table is kept.
pub const MAX_ACTION_TABLES: usize = 8;
/// Timed-out or cancelled serials remembered per app, so a late answer is
/// dropped instead of being the `bad_serial` protocol error.
const MAX_EXPIRED: usize = 256;
/// `changed` requests one surface may send between two of its commits.
/// Only the first reaches consumers; more than this is the `flood` error.
pub const FLOOD_LIMIT: u32 = 8;
/// At most one forwarded `changed` per window in this interval. A change
/// that arrives sooner is held and forwarded when the interval ends (the
/// only deadline the app's thread arms, and only while one is held).
pub const CHANGE_INTERVAL: Duration = Duration::from_millis(100);
/// The reading indicator (I8) stays on this long after the last snapshot,
/// perform, or subscription change of a consumer kind, so one-off reads
/// cannot hide in a single frame.
pub const READING_LATCH: Duration = Duration::from_secs(5);
/// Client ids of consumer connections start here, far from the public
/// socket's counter and the trusted peers' ids at the top of the range.
const CONSUMER_ID_BASE: u64 = 1 << 62;
/// Crystal's own executables the agent never reads or drives unless their
/// app id is listed in `assistant.allow_apps`: Settings (Refract) changes
/// security, network, and account settings, and the task manager (Quartz)
/// ends processes. The lock screen and every shell surface are denied
/// outright elsewhere.
pub const AGENT_SENSITIVE_EXECUTABLES: &[&str] = &["crystal-refract", "crystal-quartz"];

/// A compositor-assigned window id: 64 bits on the wire (`window_lo`,
/// `window_hi`), never reused while the compositor runs.
pub type WindowId = u64;

pub use crystal_wayland::a11y::wire;
use wire::*;

/// The two consumers. Each runs from a compiled-in executable next to the
/// compositor's own (I2); configuration only switches them on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConsumerKind {
    ScreenReader,
    Agent,
}

impl ConsumerKind {
    pub const ALL: [Self; 2] = [Self::ScreenReader, Self::Agent];

    /// `crystal_a11y_consumer_v1.kind`.
    pub const fn wire(self) -> u32 {
        match self {
            Self::ScreenReader => 0,
            Self::Agent => 1,
        }
    }

    pub const fn from_wire(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::ScreenReader),
            1 => Some(Self::Agent),
            _ => None,
        }
    }

    /// `CRYSTAL_A11Y_KIND` for the spawned consumer.
    pub const fn env_value(self) -> &'static str {
        match self {
            Self::ScreenReader => "screen_reader",
            Self::Agent => "agent",
        }
    }

    /// The executable's file name, resolved next to the compositor's own.
    pub const fn executable(self) -> &'static str {
        match self {
            Self::ScreenReader => "crystal-reader",
            Self::Agent => "crystal-agent",
        }
    }

    /// This kind's bit in `crystal_shell_v1.a11y_reading`'s `kinds`.
    pub const fn reading_bit(self) -> u32 {
        1 << self.wire()
    }

    const fn index(self) -> usize {
        self.wire() as usize
    }
}

/// What configuration allows, applied live (`ConfigWatcher`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct A11yPolicy {
    pub screen_reader: bool,
    pub assistant: AssistantSettings,
}

/// Whether `executable` (the peer's resolved executable path) sits in
/// `dir`, the directory of the compositor's own executable. This is the
/// compositor's notion of "one of Crystal's own apps"; it never looks at a
/// client's `app_id`. A secure install also needs [`install_is_trusted`].
pub fn is_sibling(dir: &Path, executable: Option<&str>) -> bool {
    executable
        .map(Path::new)
        .is_some_and(|path| path.is_absolute() && path.parent() == Some(dir))
}

/// Whether `executable` and every directory above it belong to root and are
/// not writable by group or others (`crystal_sys::fs::root_owned_file`), so
/// no process of the session's user can replace it or add a file next to
/// it (H1). `--insecure-dev-consumers` (and `cfg(test)`) skip this check.
pub fn install_is_trusted(executable: &Path) -> bool {
    crystal_sys::fs::root_owned_file(executable).is_ok()
}

/// Whether a peer running `executable` counts as one of Crystal's own apps:
/// it sits in `dir` (see [`trusted_directory`]) and, unless `insecure`, is
/// itself a root-owned install (H1).
pub fn is_crystal_executable(dir: Option<&Path>, insecure: bool, executable: Option<&str>) -> bool {
    dir.is_some_and(|dir| {
        is_sibling(dir, executable)
            && (insecure || executable.is_some_and(|path| install_is_trusted(Path::new(path))))
    })
}

/// Whether the agent needs an explicit `allow_apps` entry for a Crystal app
/// running `executable` ([`AGENT_SENSITIVE_EXECUTABLES`]).
pub fn agent_sensitive(executable: Option<&str>) -> bool {
    executable
        .and_then(|path| Path::new(path).file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| AGENT_SENSITIVE_EXECUTABLES.contains(&name))
}

/// The directory of the running compositor executable.
pub fn own_directory() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
}

/// The directory whose executables count as Crystal's own apps: the
/// compositor's own, but only when the compositor itself is installed
/// root-owned ([`install_is_trusted`]) or `insecure` is set. A user-writable
/// install (`~/.local/lib/crystal`) has none, so the agent's default
/// allow-list of Crystal apps is empty there.
pub fn trusted_directory(insecure: bool) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    (insecure || install_is_trusted(&exe)).then(|| exe.parent().map(Path::to_path_buf))?
}

/// The consumer executable for `kind` next to `own_executable`, refused
/// unless its path is absolute and, without `insecure`, it and every
/// directory above it are root-owned and not group- or world-writable
/// (H1). `NotFound` means it is not installed; `PermissionDenied` means it
/// is installed somewhere any process of the user could replace it.
pub fn consumer_executable(
    own_executable: &Path,
    kind: ConsumerKind,
    insecure: bool,
) -> std::io::Result<PathBuf> {
    helper_executable(own_executable, kind.executable(), insecure)
}

/// The trusted helper `name` (a consumer, `crystal-ime`, `crystal-capture`)
/// next to `own_executable`, refused unless its path is absolute and,
/// without `insecure`, it and every directory above it are root-owned and
/// not group- or world-writable (H1). `NotFound` means it is not
/// installed; `PermissionDenied` means it is installed somewhere any
/// process of the user could replace it.
pub fn helper_executable(
    own_executable: &Path,
    name: &str,
    insecure: bool,
) -> std::io::Result<PathBuf> {
    let mut executable = own_executable.to_path_buf();
    executable.set_file_name(name);
    // Without our own path the bare name would be looked up in PATH.
    if !executable.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "compositor executable path unknown",
        ));
    }
    if insecure {
        return if executable.is_file() {
            Ok(executable)
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} is not installed", executable.display()),
            ))
        };
    }
    match crystal_sys::fs::root_owned_file(&executable) {
        Ok(_) => Ok(executable),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(error),
        Err(error) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a root-owned install ({error}); install Crystal under a root-owned \
                 directory such as /usr/lib/crystal",
                executable.display()
            ),
        )),
    }
}

/// Inherited variables a trusted helper the compositor starts (an
/// accessibility consumer, `crystal-ime`) keeps: what it needs to reach the
/// session bus and read its configuration. Everything else (`LD_PRELOAD`,
/// `LD_LIBRARY_PATH`, `WAYLAND_DISPLAY`, tool hooks, ...) is dropped. Both
/// helpers see what the user types or reads, so it is one decision.
const HELPER_ENV_ALLOW: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "TZ",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_DATA_DIRS",
    "DBUS_SESSION_BUS_ADDRESS",
];
/// `PATH` for consumers: fixed, never the session's.
pub const CONSUMER_PATH: &str = "/usr/bin:/bin";

/// A trusted helper's environment from `inherited` (the compositor's own)
/// by an allowlist: the variables in [`HELPER_ENV_ALLOW`] and `LC_*`, and
/// the fixed [`CONSUMER_PATH`]. The caller adds the helper's own variables
/// and clears the command's environment first.
pub fn helper_environment(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = inherited
        .into_iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| {
                HELPER_ENV_ALLOW.contains(&name)
                    || (name.starts_with("LC_")
                        && name[3..].bytes().all(|b| b.is_ascii_uppercase()))
            })
        })
        .collect();
    env.push(("PATH".into(), CONSUMER_PATH.into()));
    env
}

/// The complete environment of a consumer of `kind`: the
/// [`helper_environment`] of `inherited`, and `CRYSTAL_A11Y_FD=3` and
/// `CRYSTAL_A11Y_KIND`. The caller clears the command's environment first.
pub fn consumer_environment(
    kind: ConsumerKind,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut env = helper_environment(inherited);
    env.push(("CRYSTAL_A11Y_FD".into(), "3".into()));
    env.push((
        "CRYSTAL_A11Y_KIND".into(),
        OsStr::new(kind.env_value()).into(),
    ));
    env
}

/// Strips control, invisible format, tag, and variation characters from
/// window text (I9) and bounds it to the snapshot string limit: the same
/// cleaner as snapshot text (`crystal_wayland::a11y::clean_line`).
pub fn clean_text(text: &str) -> String {
    codec::clean_line(text, MAX_STRING_BYTES)
}

/// Surfaces consumers can see as windows: every client's toplevels, and the
/// trusted peers' shell surfaces (taskbar, panels, notifications, desktop).
/// Popups and subsurfaces are not windows in this stage.
fn exposed(kind: SurfaceKind, trusted: bool) -> bool {
    kind == SurfaceKind::Application
        || (trusted
            && matches!(
                kind,
                SurfaceKind::Panel
                    | SurfaceKind::TrayPopup
                    | SurfaceKind::Notification
                    | SurfaceKind::Overlay
                    | SurfaceKind::Desktop
            ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Snapshot,
    Perform,
}

/// One request an app has not answered yet.
#[derive(Debug)]
pub(crate) struct Pending {
    consumer: u64,
    pub(crate) kind: ConsumerKind,
    consumer_serial: u32,
    provider: u64,
    surface: u32,
    window: WindowId,
    op: Op,
    deadline: Instant,
}

pub(crate) enum Answer {
    Pending(Pending),
    /// Timed out or cancelled: drop the answer quietly.
    Expired,
    /// Never pending for this client: the `bad_serial` protocol error.
    Bad,
}

/// Events for an app's `crystal_a11y_provider_v1`. Nothing in them names a
/// consumer or its kind, and serials come from a counter of the app's own.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProviderEvent {
    SnapshotRequest {
        serial: u32,
        surface: u32,
    },
    Perform {
        serial: u32,
        surface: u32,
        node: u64,
        generation: u64,
        action: u32,
        value: String,
    },
}

impl ProviderEvent {
    fn surface(&self) -> u32 {
        match self {
            Self::SnapshotRequest { surface, .. } | Self::Perform { surface, .. } => *surface,
        }
    }

    fn serial(&self) -> u32 {
        match self {
            Self::SnapshotRequest { serial, .. } | Self::Perform { serial, .. } => *serial,
        }
    }
}

/// Queued events for a consumer. Window lists are not queued: the
/// consumer's thread compares [`A11yHub::consumer_windows`] with what it
/// sent.
#[derive(Debug)]
pub(crate) enum ConsumerEvent {
    Snapshot {
        serial: u32,
        window: WindowId,
        file: File,
        size: u32,
    },
    Result {
        serial: u32,
        outcome: u32,
    },
    Changed(WindowId),
    Denied {
        window: WindowId,
        reason: u32,
    },
    /// A `subscribe` named a window this consumer cannot see (or that does
    /// not exist): answered as if it were gone, which reveals nothing.
    Removed(WindowId),
    /// A screen reader key (`crystal_a11y_consumer_v1.command`).
    Command(u32),
}

/// A consumer `perform` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PerformRequest {
    pub(crate) node: u64,
    /// The generation of the snapshot the consumer read the node from.
    pub(crate) generation: u64,
    pub(crate) action: Action,
    pub(crate) value: String,
}

/// A window as one consumer may see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowView {
    pub(crate) id: WindowId,
    pub(crate) app_id: String,
    pub(crate) title: String,
    pub(crate) trusted: bool,
    pub(crate) focused: bool,
}

/// Why an app's snapshot cannot be delivered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RebuildError {
    /// Not a memfd with all four seals: protocol error.
    Unsealed,
    /// Over [`MAX_SNAPSHOT_BYTES`] or past the end of the file: protocol error.
    TooLarge,
    /// Failed to decode (or to re-encode): outcome `invalid`.
    Invalid,
    /// The agent asked and the whole window is private.
    Private,
}

/// A validated, sanitised snapshot in a fresh sealed memfd.
#[derive(Debug)]
pub(crate) struct Rebuilt {
    pub(crate) file: File,
    pub(crate) size: u32,
    /// The app's generation for the snapshot (its `semantic_revision`).
    generation: u64,
    /// The window's content is private (its root, or every top-level node
    /// under the root): the agent never sees the window again.
    root_private: bool,
    /// Node ids and the actions the consumer may ask for on them.
    table: Vec<(u64, ActionFlags)>,
}

/// Reads an app's snapshot, validates it, applies I3 (secret values) and,
/// for the agent, I6 (private subtrees, no `focus`, no focus state on secret
/// nodes), and writes the result into a new sealed memfd. Bounded and
/// synchronous on sealed memory only: the app can no longer change or grow
/// the file, and nothing is mapped.
pub(crate) fn rebuild(file: &File, size: u32, kind: ConsumerKind) -> Result<Rebuilt, RebuildError> {
    if !crystal_sys::shm::is_sealed(file).unwrap_or(false) {
        return Err(RebuildError::Unsealed);
    }
    let size = size as usize;
    if size > MAX_SNAPSHOT_BYTES || file.metadata().map_or(true, |m| m.len() < size as u64) {
        return Err(RebuildError::TooLarge);
    }
    let bytes = crystal_sys::shm::read_sealed(file, size, MAX_SNAPSHOT_BYTES)
        .map_err(|_| RebuildError::Invalid)?;
    let mut snapshot = codec::decode(&bytes).map_err(|_| RebuildError::Invalid)?;
    drop(bytes);
    let agent = kind == ConsumerKind::Agent;
    codec::sanitize(
        &mut snapshot,
        SanitizePolicy {
            drop_private: agent,
        },
    );
    for node in &mut snapshot.nodes {
        // A second layer over sanitize: nothing secret carries a value.
        if node.states.contains(StateFlags::SECRET) {
            node.value = None;
            node.actions.remove(ActionFlags::SET_VALUE);
            // Whether a secret field has focus tells the agent when the
            // user types a password (M4).
            if agent {
                node.states.remove(StateFlags::FOCUSED);
            }
        }
        // The agent cannot move keyboard focus in this stage (M4): it could
        // steal focus from a password field mid-typing.
        if agent {
            node.actions.remove(ActionFlags::FOCUS);
        }
    }
    let root_private = snapshot.nodes.first().is_some_and(|root| {
        root.states.contains(StateFlags::PRIVATE)
            || (!root.children.is_empty()
                && root.children.iter().all(|&child| {
                    snapshot
                        .nodes
                        .get(child as usize)
                        .is_some_and(|node| node.states.contains(StateFlags::PRIVATE))
                }))
    });
    if agent && root_private {
        return Err(RebuildError::Private);
    }
    let mut table: Vec<(u64, ActionFlags)> = snapshot
        .nodes
        .iter()
        .filter(|node| node.actions != ActionFlags::NONE)
        .filter(|node| {
            !agent
                || !(node.states.contains(StateFlags::SECRET)
                    || node.states.contains(StateFlags::PRIVATE))
        })
        .map(|node| (node.id, node.actions))
        .collect();
    table.sort_unstable_by_key(|&(id, _)| id);
    table.dedup_by_key(|&mut (id, _)| id);
    let encoded = codec::encode(&snapshot).map_err(|_| RebuildError::Invalid)?;
    let file = crystal_sys::shm::sealed_memfd("crystal-a11y-snapshot", &encoded)
        .map_err(|_| RebuildError::Invalid)?;
    Ok(Rebuilt {
        file,
        size: encoded.len() as u32,
        generation: snapshot.generation,
        root_private,
        table,
    })
}

/// Rate limiting of one surface's forwarded `changed` (M6).
#[derive(Clone, Copy, Debug)]
struct ChangeGate {
    last: Instant,
    held: bool,
}

#[derive(Default)]
struct ClientRecord {
    trusted: bool,
    crystal_app: bool,
    /// One of [`AGENT_SENSITIVE_EXECUTABLES`], from the executable.
    agent_sensitive: bool,
    /// The client bound `crystal_a11y_provider_v1`.
    provider: bool,
    events: VecDeque<ProviderEvent>,
    /// Surfaces consumers follow, with how many consumers follow each.
    subscribed: HashMap<u32, u32>,
    /// Surfaces the app was told `subscribe(surface, 1)` for.
    sent: HashSet<u32>,
    expired: VecDeque<u32>,
    /// This app's own serial counter (L4): serials never reveal how much
    /// other apps are asked.
    last_serial: u32,
    /// Surfaces the app declared private (`set_private`).
    private_surfaces: HashSet<u32>,
    /// Per subscribed surface, when a `changed` was last forwarded.
    changes: HashMap<u32, ChangeGate>,
}

impl ClientRecord {
    fn expire(&mut self, serial: u32) {
        if self.expired.len() == MAX_EXPIRED {
            self.expired.pop_front();
        }
        self.expired.push_back(serial);
    }
}

/// The actions the latest snapshot of one window delivered to a consumer
/// allows, and that snapshot's generation.
struct ActionTable {
    window: WindowId,
    generation: u64,
    actions: Vec<(u64, ActionFlags)>,
}

struct Consumer {
    kind: ConsumerKind,
    hello: bool,
    subscriptions: HashSet<WindowId>,
    events: VecDeque<ConsumerEvent>,
    /// Windows with a `changed` already queued (coalescing).
    queued_changes: HashSet<WindowId>,
    tables: VecDeque<ActionTable>,
}

impl Consumer {
    /// Drops queued snapshots and changes of windows `blocked` selects.
    /// Each dropped snapshot is answered `outcome` instead. Returns whether
    /// anything was dropped.
    fn purge(&mut self, blocked: impl Fn(WindowId) -> bool, outcome: u32) -> bool {
        let mut purged = false;
        let queued_changes = &mut self.queued_changes;
        for event in &mut self.events {
            if let ConsumerEvent::Snapshot { serial, window, .. } = *event
                && blocked(window)
            {
                *event = ConsumerEvent::Result { serial, outcome };
                purged = true;
            }
        }
        self.events.retain(|event| match event {
            ConsumerEvent::Changed(window) if blocked(*window) => {
                queued_changes.remove(window);
                purged = true;
                false
            }
            _ => true,
        });
        let tables = self.tables.len();
        self.tables.retain(|table| !blocked(table.window));
        purged || tables != self.tables.len()
    }
}

enum Denial {
    /// The window is blocked for this consumer (`denied` + reason); it is
    /// not in the consumer's window list.
    Window(u32),
    /// The window is readable but this action is not allowed.
    Action,
}

/// The lock screen as a window for the screen reader.
struct LockWindow {
    id: WindowId,
    tree: codec::A11ySnapshot,
}

/// The lock screen window's `app_id` and title.
pub const LOCK_APP_ID: &str = "crystal-lock";
pub const LOCK_TITLE: &str = "Lock screen";

/// Broker state shared by all inner-server client threads. Lock order:
/// surfaces, then input, then this.
pub(crate) struct A11yHub {
    policy: A11yPolicy,
    /// Locked, blanked, or on an inactive VT.
    gate_closed: bool,
    /// Locked, and the output is on: the lock screen is what is shown.
    lock_showing: bool,
    /// The lock screen's public tree, which the compositor builds itself
    /// (`lock::LockScreen::a11y_tree`). Served to screen readers only, and
    /// only while [`Self::lock_showing`].
    lock: Option<LockWindow>,
    /// Executables in this directory count as Crystal's own apps. `None`
    /// unless the install is root-owned (or the install check is off).
    crystal_dir: Option<PathBuf>,
    /// `--insecure-dev-consumers` (and `cfg(test)`): sibling executables
    /// need not be root-owned to count as Crystal's own apps.
    insecure_install: bool,
    timeout: Duration,
    latch: Duration,
    clients: HashMap<u64, ClientRecord>,
    windows: HashMap<(u64, u32), WindowId>,
    window_keys: HashMap<WindowId, (u64, u32)>,
    /// Windows a snapshot showed to be private as a whole (L2).
    private_windows: HashSet<WindowId>,
    last_window: WindowId,
    consumers: HashMap<u64, Consumer>,
    next_consumer: u64,
    /// Keyed by app and that app's serial.
    pending: HashMap<(u64, u32), Pending>,
    /// Per consumer kind, until when the reading indicator stays on.
    reading_until: [Option<Instant>; 2],
    reading: u32,
    shell_client: u64,
    wake: HashSet<u64>,
}

impl Default for A11yHub {
    fn default() -> Self {
        Self {
            policy: A11yPolicy::default(),
            gate_closed: false,
            lock_showing: false,
            lock: None,
            crystal_dir: None,
            insecure_install: cfg!(test),
            timeout: REQUEST_TIMEOUT,
            latch: READING_LATCH,
            clients: HashMap::new(),
            windows: HashMap::new(),
            window_keys: HashMap::new(),
            private_windows: HashSet::new(),
            last_window: 0,
            consumers: HashMap::new(),
            next_consumer: CONSUMER_ID_BASE,
            pending: HashMap::new(),
            reading_until: [None; 2],
            reading: 0,
            shell_client: u64::MAX,
            wake: HashSet::new(),
        }
    }
}

pub(crate) type SharedHub = Arc<Mutex<A11yHub>>;

impl A11yHub {
    pub(crate) fn new(crystal_dir: Option<PathBuf>, shell_client: u64) -> Self {
        Self {
            crystal_dir,
            shell_client,
            ..Self::default()
        }
    }

    /// Whether a peer running `executable` counts as one of Crystal's own
    /// apps: it sits in [`Self::crystal_dir`] and, unless the install check
    /// is off, is itself root-owned (H1).
    #[cfg(test)]
    pub(crate) fn is_crystal_executable(&self, executable: Option<&str>) -> bool {
        let (dir, insecure) = self.install_trust();
        is_crystal_executable(dir.as_deref(), insecure, executable)
    }

    /// The Crystal directory and whether the install check is off, for
    /// [`is_crystal_executable`] outside the lock.
    pub(crate) fn install_trust(&self) -> (Option<PathBuf>, bool) {
        (self.crystal_dir.clone(), self.insecure_install)
    }

    /// `--insecure-dev-consumers`: trust the compositor's own directory
    /// whoever owns it.
    pub(crate) fn trust_insecure_install(&mut self) {
        self.insecure_install = true;
        self.crystal_dir = own_directory();
    }

    #[cfg(test)]
    pub(crate) fn set_crystal_dir(&mut self, dir: Option<PathBuf>) {
        self.crystal_dir = dir;
    }

    #[cfg(test)]
    pub(crate) fn set_insecure_install(&mut self, insecure: bool) {
        self.insecure_install = insecure;
    }

    #[cfg(test)]
    pub(crate) fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    #[cfg(test)]
    pub(crate) fn set_reading_latch(&mut self, latch: Duration) {
        self.latch = latch;
    }

    /// Client ids whose threads must run their send step.
    pub(crate) fn take_wake(&mut self) -> Vec<u64> {
        self.wake.drain().collect()
    }

    /// The reading kinds at `now` (I8), dropping latches that ran out.
    pub(crate) fn reading_kinds_at(&mut self, now: Instant) -> u32 {
        self.refresh_reading_at(now);
        self.reading
    }

    /// When the earliest reading latch runs out: the shell's thread's only
    /// broker deadline, and only while a latch holds.
    pub(crate) fn reading_deadline(&self) -> Option<Instant> {
        self.reading_until.iter().flatten().min().copied()
    }

    pub(crate) fn register_client(
        &mut self,
        client: u64,
        trusted: bool,
        crystal_app: bool,
        agent_sensitive: bool,
    ) {
        self.clients.insert(
            client,
            ClientRecord {
                trusted,
                crystal_app,
                agent_sensitive,
                ..ClientRecord::default()
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn consumers_for_test(&self) -> Vec<u64> {
        self.consumers.keys().copied().collect()
    }

    #[cfg(test)]
    pub(crate) fn crystal_app(&self, client: u64) -> Option<bool> {
        self.clients.get(&client).map(|record| record.crystal_app)
    }

    /// Records a consumer connection the compositor is about to serve and
    /// returns its client id. Its kind is fixed here, never by `hello`.
    pub(crate) fn register_consumer(&mut self, kind: ConsumerKind) -> u64 {
        self.next_consumer += 1;
        let id = self.next_consumer;
        self.consumers.insert(
            id,
            Consumer {
                kind,
                hello: false,
                subscriptions: HashSet::new(),
                events: VecDeque::new(),
                queued_changes: HashSet::new(),
                tables: VecDeque::new(),
            },
        );
        id
    }

    pub(crate) fn consumer_kind(&self, client: u64) -> Option<ConsumerKind> {
        self.consumers.get(&client).map(|consumer| consumer.kind)
    }

    /// A screen reader said hello, is switched on, and the gate is open or
    /// the lock screen is served to it: the compositor then keeps its keys
    /// (Super+Alt) from apps and the lock screen's password field.
    pub(crate) fn reader_listening(&self) -> bool {
        (!self.gate_closed || self.lock_served())
            && self.policy.screen_reader
            && self
                .consumers
                .values()
                .any(|consumer| consumer.kind == ConsumerKind::ScreenReader && consumer.hello)
    }

    /// Queues a screen reader key for every listening reader, at most
    /// [`MAX_QUEUED_COMMANDS`] each.
    pub(crate) fn reader_command(&mut self, command: u32) {
        if !self.reader_listening() {
            return;
        }
        for (&id, consumer) in &mut self.consumers {
            if consumer.kind != ConsumerKind::ScreenReader || !consumer.hello {
                continue;
            }
            let queued = consumer
                .events
                .iter()
                .filter(|event| matches!(event, ConsumerEvent::Command(_)))
                .count();
            if queued < MAX_QUEUED_COMMANDS {
                consumer.events.push_back(ConsumerEvent::Command(command));
                self.wake.insert(id);
            }
        }
    }

    /// The consumer was switched off or disconnected.
    pub(crate) fn consumer_closed(&self, client: u64) -> bool {
        !self.consumers.contains_key(&client)
    }

    pub(crate) fn consumer_hello(&mut self, client: u64) {
        if let Some(consumer) = self.consumers.get_mut(&client) {
            consumer.hello = true;
            self.wake.insert(client);
        }
        self.refresh_reading();
    }

    /// Disconnects every consumer of `kind` at once (switched off).
    pub(crate) fn close_consumers(&mut self, kind: ConsumerKind) {
        let ids: Vec<u64> = self
            .consumers
            .iter()
            .filter(|(_, consumer)| consumer.kind == kind)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.remove_consumer(id);
            self.wake.insert(id);
        }
        self.refresh_reading();
    }

    /// Applies a new policy at once (M2): pending requests are cancelled
    /// (`denied`), and for windows the new policy blocks, subscriptions end
    /// with `denied`, action tables are dropped, and queued snapshots are
    /// answered `denied` instead. Consumers snapshot again before acting.
    pub(crate) fn set_policy(&mut self, policy: A11yPolicy, surfaces: &[SurfaceSnapshot]) {
        if self.policy == policy {
            return;
        }
        self.policy = policy;
        let keys: Vec<(u64, u32)> = self.pending.keys().copied().collect();
        for key in keys {
            self.cancel(key, OUTCOME_DENIED);
        }
        let ids: Vec<u64> = self.consumers.keys().copied().collect();
        for id in ids {
            let kind = self.consumers[&id].kind;
            let mut blocked: HashMap<WindowId, Option<u32>> = HashMap::new();
            for (&window, &key) in &self.window_keys {
                let surface = surfaces.iter().find(|s| (s.client_id, s.surface_id) == key);
                let denial = match surface {
                    None => Some(None),
                    Some(surface) => match self.check(kind, key, window, surface, true) {
                        Ok(()) => None,
                        Err(Denial::Window(reason)) => Some(Some(reason)),
                        Err(Denial::Action) => Some(None),
                    },
                };
                if let Some(reason) = denial {
                    blocked.insert(window, reason);
                }
            }
            if let Some(consumer) = self.consumers.get_mut(&id) {
                consumer.purge(|window| blocked.contains_key(&window), OUTCOME_DENIED);
            }
            let subscribed: Vec<WindowId> =
                self.consumers[&id].subscriptions.iter().copied().collect();
            for window in subscribed {
                if let Some(Some(reason)) = blocked.get(&window) {
                    let reason = *reason;
                    self.end_subscription(id, window);
                    self.queue(id, ConsumerEvent::Denied { window, reason });
                }
            }
        }
        // Each consumer re-checks its window list.
        self.wake.extend(self.consumers.keys().copied());
        self.refresh_reading();
    }

    pub(crate) fn set_gate(&mut self, locked: bool, output_active: bool) {
        let closed = locked || !output_active;
        let showing = locked && output_active;
        if showing != self.lock_showing {
            self.lock_showing = showing;
            if !showing {
                self.drop_lock_subscriptions();
            }
            self.wake_screen_readers();
        }
        if closed == self.gate_closed {
            return;
        }
        self.gate_closed = closed;
        if closed {
            let ids: Vec<u64> = self.consumers.keys().copied().collect();
            for id in ids {
                let windows: Vec<WindowId> =
                    self.consumers[&id].subscriptions.iter().copied().collect();
                for window in windows {
                    self.end_subscription(id, window);
                    self.queue(
                        id,
                        ConsumerEvent::Denied {
                            window,
                            reason: REASON_LOCKED,
                        },
                    );
                }
                // Nothing already rebuilt is delivered behind the lock (M2).
                if let Some(consumer) = self.consumers.get_mut(&id) {
                    consumer.purge(|_| true, OUTCOME_DENIED);
                    consumer.tables.clear();
                }
            }
            let keys: Vec<(u64, u32)> = self.pending.keys().copied().collect();
            for key in keys {
                self.cancel(key, OUTCOME_DENIED);
            }
        }
        self.wake.extend(self.consumers.keys().copied());
        self.refresh_reading();
    }

    /// The lock screen's public tree, or `None` once unlocked. The tree is
    /// compared with the last one: an unchanged tree (typing a password
    /// changes nothing in it) sends nothing. A changed one moves the
    /// generation and tells subscribed screen readers.
    pub(crate) fn set_lock_tree(&mut self, tree: Option<codec::A11ySnapshot>) {
        match (tree, self.lock.as_mut()) {
            (None, None) => {}
            (None, Some(_)) => {
                self.drop_lock_subscriptions();
                self.lock = None;
                self.wake_screen_readers();
            }
            (Some(mut tree), None) => {
                let Some(id) = self.last_window.checked_add(1) else {
                    return;
                };
                self.last_window = id;
                tree.generation = 1;
                self.lock = Some(LockWindow { id, tree });
                self.wake_screen_readers();
            }
            (Some(mut tree), Some(lock)) => {
                tree.generation = lock.tree.generation;
                if tree == lock.tree {
                    return;
                }
                tree.generation = lock.tree.generation.wrapping_add(1);
                lock.tree = tree;
                let window = lock.id;
                if self.lock_served() {
                    self.forward_change(window);
                }
            }
        }
    }

    /// The lock window is listed: locked with the output on, a tree set,
    /// and the screen reader switched on.
    fn lock_served(&self) -> bool {
        self.lock_showing && self.lock.is_some() && self.policy.screen_reader
    }

    fn lock_window(&self) -> Option<WindowId> {
        self.lock.as_ref().map(|lock| lock.id)
    }

    fn drop_lock_subscriptions(&mut self) {
        let Some(window) = self.lock_window() else {
            return;
        };
        for consumer in self.consumers.values_mut() {
            consumer.subscriptions.remove(&window);
            if consumer.queued_changes.remove(&window) {
                consumer
                    .events
                    .retain(|event| !matches!(event, ConsumerEvent::Changed(w) if *w == window));
            }
        }
    }

    fn wake_screen_readers(&mut self) {
        self.wake.extend(
            self.consumers
                .iter()
                .filter(|(_, consumer)| consumer.kind == ConsumerKind::ScreenReader)
                .map(|(&id, _)| id),
        );
    }

    /// Serves a request for the lock window: snapshots are answered from
    /// the compositor's own tree, actions are denied (the password field
    /// takes keys directly).
    fn lock_request(&mut self, client: u64, serial: u32, perform: bool) {
        let tree = self.lock.as_ref().map(|lock| codec::encode(&lock.tree));
        let event = match tree {
            Some(Ok(bytes)) if !perform => {
                match crystal_sys::shm::sealed_memfd("crystal-a11y-lock", &bytes) {
                    Ok(file) => ConsumerEvent::Snapshot {
                        serial,
                        window: self.lock_window().unwrap_or(0),
                        file,
                        size: bytes.len() as u32,
                    },
                    Err(_) => ConsumerEvent::Result {
                        serial,
                        outcome: OUTCOME_INVALID,
                    },
                }
            }
            Some(_) if perform => ConsumerEvent::Result {
                serial,
                outcome: OUTCOME_DENIED,
            },
            _ => ConsumerEvent::Result {
                serial,
                outcome: OUTCOME_INVALID,
            },
        };
        self.queue(client, event);
    }

    /// A surface entered the shared surface list (first commit of a map).
    pub(crate) fn window_mapped(&mut self, client: u64, surface: u32, kind: SurfaceKind) {
        let trusted = self.clients.get(&client).is_some_and(|r| r.trusted);
        if !exposed(kind, trusted) {
            return;
        }
        self.window_gone(client, surface, true);
        // Window ids are 64-bit and never reused (L5).
        let Some(id) = self.last_window.checked_add(1) else {
            return;
        };
        self.last_window = id;
        self.windows.insert((client, surface), id);
        self.window_keys.insert(id, (client, surface));
        self.wake.extend(self.consumers.keys().copied());
    }

    /// A window left the surface list. `alive`: the `wl_surface` still
    /// exists, so the app can be told to stop reporting it.
    pub(crate) fn window_gone(&mut self, client: u64, surface: u32, alive: bool) {
        if let Some(record) = self.clients.get_mut(&client) {
            if !alive {
                record.sent.remove(&surface);
                record.events.retain(|event| event.surface() != surface);
                record.private_surfaces.remove(&surface);
            }
            record.changes.remove(&surface);
            if record.subscribed.remove(&surface).is_some() {
                self.wake.insert(client);
            }
        }
        let Some(id) = self.windows.remove(&(client, surface)) else {
            return;
        };
        self.window_keys.remove(&id);
        self.private_windows.remove(&id);
        for (&consumer_id, consumer) in &mut self.consumers {
            consumer.subscriptions.remove(&id);
            consumer.purge(|window| window == id, OUTCOME_UNKNOWN);
            self.wake.insert(consumer_id);
        }
        let keys: Vec<(u64, u32)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.window == id)
            .map(|(&key, _)| key)
            .collect();
        for key in keys {
            self.cancel(key, OUTCOME_UNKNOWN);
        }
        self.refresh_reading();
    }

    /// A client disconnected: its windows, pending answers, and, for a
    /// consumer, its subscriptions and requests go with it.
    pub(crate) fn client_gone(&mut self, client: u64) {
        if self.consumers.contains_key(&client) {
            self.remove_consumer(client);
        }
        let surfaces: Vec<u32> = self
            .windows
            .keys()
            .filter(|(owner, _)| *owner == client)
            .map(|&(_, surface)| surface)
            .collect();
        for surface in surfaces {
            self.window_gone(client, surface, false);
        }
        self.provider_destroyed(client);
        self.clients.remove(&client);
        self.refresh_reading();
    }

    pub(crate) fn provider_bound(&mut self, client: u64) {
        if let Some(record) = self.clients.get_mut(&client) {
            record.provider = true;
            record.sent.clear();
            self.wake.insert(client);
        }
    }

    /// The app destroyed its provider: requests to it are answered unknown.
    pub(crate) fn provider_destroyed(&mut self, client: u64) {
        if let Some(record) = self.clients.get_mut(&client) {
            record.provider = false;
            record.sent.clear();
            record.events.clear();
        }
        let keys: Vec<(u64, u32)> = self
            .pending
            .keys()
            .filter(|(provider, _)| *provider == client)
            .copied()
            .collect();
        for key in keys {
            self.cancel(key, OUTCOME_UNKNOWN);
        }
        self.refresh_reading();
    }

    /// The app declared `surface` private as a whole (`set_private`): the
    /// agent never sees it, for as long as the `wl_surface` lives.
    pub(crate) fn provider_set_private(&mut self, client: u64, surface: u32) {
        let Some(record) = self.clients.get_mut(&client) else {
            return;
        };
        if record.private_surfaces.insert(surface) && self.windows.contains_key(&(client, surface))
        {
            self.wake.extend(self.consumers.keys().copied());
        }
    }

    /// Subscribe changes, then requests, for the app's provider.
    pub(crate) fn take_provider_events(
        &mut self,
        client: u64,
    ) -> (Vec<(u32, bool)>, Vec<ProviderEvent>) {
        let Some(record) = self.clients.get_mut(&client).filter(|r| r.provider) else {
            return (Vec::new(), Vec::new());
        };
        let mut changes: Vec<(u32, bool)> = record
            .sent
            .iter()
            .filter(|surface| !record.subscribed.contains_key(surface))
            .map(|&surface| (surface, false))
            .chain(
                record
                    .subscribed
                    .keys()
                    .filter(|surface| !record.sent.contains(surface))
                    .map(|&surface| (surface, true)),
            )
            .collect();
        changes.sort_unstable();
        for &(surface, on) in &changes {
            if on {
                record.sent.insert(surface);
            } else {
                record.sent.remove(&surface);
            }
        }
        (changes, record.events.drain(..).collect())
    }

    pub(crate) fn take_consumer_events(&mut self, client: u64) -> Vec<ConsumerEvent> {
        let Some(consumer) = self.consumers.get_mut(&client) else {
            return Vec::new();
        };
        consumer.queued_changes.clear();
        consumer.events.drain(..).collect()
    }

    fn surface<'s>(
        &self,
        window: WindowId,
        surfaces: &'s [SurfaceSnapshot],
    ) -> Option<((u64, u32), &'s SurfaceSnapshot)> {
        let key = *self.window_keys.get(&window)?;
        surfaces
            .iter()
            .find(|s| (s.client_id, s.surface_id) == key)
            .map(|surface| (key, surface))
    }

    /// I6, for one consumer and one window.
    fn check(
        &self,
        kind: ConsumerKind,
        key: (u64, u32),
        window: WindowId,
        surface: &SurfaceSnapshot,
        act: bool,
    ) -> Result<(), Denial> {
        if self.gate_closed {
            return Err(Denial::Window(REASON_LOCKED));
        }
        let record = self.clients.get(&key.0);
        let flag = |f: fn(&ClientRecord) -> bool| record.is_some_and(f);
        match kind {
            ConsumerKind::ScreenReader => {
                if self.policy.screen_reader {
                    Ok(())
                } else {
                    Err(Denial::Window(REASON_DISABLED))
                }
            }
            ConsumerKind::Agent => {
                let assistant = &self.policy.assistant;
                if !assistant.enabled {
                    return Err(Denial::Window(REASON_DISABLED));
                }
                // Shell surfaces show other apps' content (clipboard
                // history, notifications): never the agent's in this stage.
                if flag(|r| r.trusted) {
                    return Err(Denial::Window(REASON_PRIVATE));
                }
                if self.private_windows.contains(&window)
                    || record.is_some_and(|r| r.private_surfaces.contains(&key.1))
                {
                    return Err(Denial::Window(REASON_PRIVATE));
                }
                if !assistant.app_allowed(&surface.app_id, flag(|r| r.crystal_app)) {
                    return Err(Denial::Window(REASON_POLICY));
                }
                // Settings and the task manager only by explicit opt-in.
                if flag(|r| r.agent_sensitive) && !assistant.allow_apps.contains(&surface.app_id) {
                    return Err(Denial::Window(REASON_POLICY));
                }
                if act && !assistant.act {
                    return Err(Denial::Action);
                }
                Ok(())
            }
        }
    }

    /// The windows `client` may see, and the focused one among them (0 for
    /// none). `None` before `hello`. Subscriptions to windows that became
    /// blocked end here with `denied`, and their action tables and queued
    /// snapshots go with them.
    pub(crate) fn consumer_windows(
        &mut self,
        client: u64,
        surfaces: &[SurfaceSnapshot],
        focus: Option<(u64, u32)>,
    ) -> Option<(Vec<WindowView>, WindowId)> {
        let consumer = self.consumers.get(&client)?;
        if !consumer.hello {
            return None;
        }
        let kind = consumer.kind;
        if kind == ConsumerKind::ScreenReader && self.lock_served() {
            let id = self.lock_window().unwrap_or(0);
            let view = WindowView {
                id,
                app_id: LOCK_APP_ID.into(),
                title: LOCK_TITLE.into(),
                trusted: true,
                focused: true,
            };
            return Some((vec![view], id));
        }
        let by_key: HashMap<(u64, u32), &SurfaceSnapshot> = surfaces
            .iter()
            .map(|surface| ((surface.client_id, surface.surface_id), surface))
            .collect();
        let mut views = Vec::new();
        let mut blocked = HashMap::new();
        let mut focused = 0;
        for (&key, &id) in &self.windows {
            let Some(surface) = by_key.get(&key) else {
                continue;
            };
            match self.check(kind, key, id, surface, false) {
                Err(Denial::Window(reason)) => {
                    blocked.insert(id, reason);
                }
                _ => {
                    let is_focused = focus == Some(key);
                    if is_focused {
                        focused = id;
                    }
                    views.push(WindowView {
                        id,
                        app_id: clean_text(&surface.app_id),
                        title: clean_text(&surface.title),
                        trusted: self.clients.get(&key.0).is_some_and(|r| r.trusted),
                        focused: is_focused,
                    });
                }
            }
        }
        views.sort_unstable_by_key(|view| view.id);
        if !blocked.is_empty() {
            let mut known: Vec<WindowId> = self.consumers[&client]
                .subscriptions
                .iter()
                .copied()
                .filter(|window| blocked.contains_key(window))
                .collect();
            if let Some(consumer) = self.consumers.get_mut(&client) {
                consumer.purge(|window| blocked.contains_key(&window), OUTCOME_DENIED);
            }
            known.sort_unstable();
            for window in known {
                self.end_subscription(client, window);
                self.queue(
                    client,
                    ConsumerEvent::Denied {
                        window,
                        reason: blocked[&window],
                    },
                );
            }
        }
        self.refresh_reading();
        Some((views, focused))
    }

    fn live_consumer(&self, client: u64) -> Option<ConsumerKind> {
        self.consumers
            .get(&client)
            .filter(|consumer| consumer.hello)
            .map(|consumer| consumer.kind)
    }

    pub(crate) fn consumer_subscribe(
        &mut self,
        client: u64,
        window: WindowId,
        on: bool,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
    ) {
        let Some(kind) = self.live_consumer(client) else {
            return;
        };
        self.note_reading(kind, now);
        if !on {
            self.end_subscription(client, window);
            self.refresh_reading();
            return;
        }
        if Some(window) == self.lock_window() {
            if kind == ConsumerKind::ScreenReader && self.lock_served() {
                if let Some(consumer) = self.consumers.get_mut(&client) {
                    consumer.subscriptions.insert(window);
                }
            } else {
                self.queue(client, ConsumerEvent::Removed(window));
            }
            self.refresh_reading();
            return;
        }
        // A window this consumer cannot see answers like one that does not
        // exist (L3).
        let visible = self
            .surface(window, surfaces)
            .filter(|&(key, surface)| self.check(kind, key, window, surface, false).is_ok());
        let Some((key, _)) = visible else {
            self.queue(client, ConsumerEvent::Removed(window));
            return;
        };
        if self
            .consumers
            .get_mut(&client)
            .is_some_and(|consumer| consumer.subscriptions.insert(window))
            && let Some(record) = self.clients.get_mut(&key.0)
        {
            *record.subscribed.entry(key.1).or_insert(0) += 1;
            self.wake.insert(key.0);
        }
        self.refresh_reading();
    }

    pub(crate) fn consumer_snapshot(
        &mut self,
        client: u64,
        serial: u32,
        window: WindowId,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
    ) {
        self.request(client, serial, window, surfaces, now, None);
    }

    pub(crate) fn consumer_perform(
        &mut self,
        client: u64,
        serial: u32,
        window: WindowId,
        perform: PerformRequest,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
    ) {
        self.request(client, serial, window, surfaces, now, Some(perform));
    }

    fn request(
        &mut self,
        client: u64,
        serial: u32,
        window: WindowId,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
        perform: Option<PerformRequest>,
    ) {
        let Some(kind) = self.live_consumer(client) else {
            return;
        };
        // Asking counts as reading, answered or not (I8).
        self.note_reading(kind, now);
        let reply = |hub: &mut Self, outcome| {
            hub.queue(client, ConsumerEvent::Result { serial, outcome });
            hub.refresh_reading();
        };
        if Some(window) == self.lock_window() {
            if kind == ConsumerKind::ScreenReader && self.lock_served() {
                self.lock_request(client, serial, perform.is_some());
                return self.refresh_reading();
            }
            return reply(self, OUTCOME_UNKNOWN);
        }
        let Some((key, surface)) = self.surface(window, surfaces) else {
            return reply(self, OUTCOME_UNKNOWN);
        };
        // A window outside this consumer's list is `unknown`, exactly like
        // one that does not exist (L3); `denied` is only for windows it can
        // see but not act on.
        if self.check(kind, key, window, surface, false).is_err() {
            return reply(self, OUTCOME_UNKNOWN);
        }
        if perform.is_some() && self.check(kind, key, window, surface, true).is_err() {
            return reply(self, OUTCOME_DENIED);
        }
        if let Some(request) = &perform {
            // Only nodes the latest delivered snapshot offered the action on
            // (secret and, for the agent, private nodes offer none), and only
            // against that same snapshot (M1).
            let Some(table) = self.consumers[&client]
                .tables
                .iter()
                .find(|table| table.window == window)
            else {
                return reply(self, OUTCOME_DENIED);
            };
            if table.generation != request.generation {
                return reply(self, OUTCOME_REFUSED);
            }
            let allowed = table
                .actions
                .binary_search_by_key(&request.node, |&(id, _)| id)
                .ok()
                .is_some_and(|index| table.actions[index].1.contains(request.action.flag()));
            if !allowed {
                return reply(self, OUTCOME_DENIED);
            }
        }
        if !self.clients.get(&key.0).is_some_and(|r| r.provider) {
            return reply(self, OUTCOME_UNKNOWN);
        }
        let (waiting, waiting_here) = self
            .pending
            .values()
            .filter(|p| p.consumer == client)
            .fold((0, 0), |(all, here), p| {
                (all + 1, here + usize::from(p.provider == key.0))
            });
        if waiting >= MAX_PENDING || waiting_here >= MAX_PENDING_PER_APP {
            return reply(self, OUTCOME_BUSY);
        }
        let provider_serial = self.next_serial(key.0);
        let op = if perform.is_some() {
            Op::Perform
        } else {
            Op::Snapshot
        };
        self.pending.insert(
            (key.0, provider_serial),
            Pending {
                consumer: client,
                kind,
                consumer_serial: serial,
                provider: key.0,
                surface: key.1,
                window,
                op,
                deadline: now + self.timeout,
            },
        );
        let event = match perform {
            None => ProviderEvent::SnapshotRequest {
                serial: provider_serial,
                surface: key.1,
            },
            Some(request) => ProviderEvent::Perform {
                serial: provider_serial,
                surface: key.1,
                node: request.node,
                generation: request.generation,
                action: request.action.to_wire(),
                value: request.value,
            },
        };
        if let Some(record) = self.clients.get_mut(&key.0) {
            record.events.push_back(event);
        }
        self.wake.insert(key.0);
        self.refresh_reading();
    }

    fn next_serial(&mut self, provider: u64) -> u32 {
        let Some(record) = self.clients.get_mut(&provider) else {
            return 1;
        };
        loop {
            record.last_serial = record.last_serial.wrapping_add(1);
            let serial = record.last_serial;
            if serial != 0
                && !self.pending.contains_key(&(provider, serial))
                && !record.expired.contains(&serial)
            {
                return serial;
            }
        }
    }

    /// Takes the pending request an app's answer names.
    pub(crate) fn take_answer(&mut self, provider: u64, serial: u32, op: Op) -> Answer {
        let key = (provider, serial);
        if self.pending.get(&key).is_some_and(|p| p.op == op) {
            let pending = self.pending.remove(&key).expect("checked above");
            self.refresh_reading();
            return Answer::Pending(pending);
        }
        if let Some(record) = self.clients.get_mut(&provider)
            && let Some(index) = record.expired.iter().position(|&s| s == serial)
        {
            record.expired.remove(index);
            return Answer::Expired;
        }
        Answer::Bad
    }

    /// Re-checks policy for an answer (I6): the window must still be the
    /// one asked about and still allowed for the consumer.
    fn recheck(&mut self, pending: &Pending, surfaces: &[SurfaceSnapshot]) -> bool {
        if !self.consumers.contains_key(&pending.consumer) {
            return false;
        }
        let serial = pending.consumer_serial;
        let current = self
            .surface(pending.window, surfaces)
            .filter(|(key, _)| *key == (pending.provider, pending.surface));
        let Some((key, surface)) = current else {
            self.queue(
                pending.consumer,
                ConsumerEvent::Result {
                    serial,
                    outcome: OUTCOME_UNKNOWN,
                },
            );
            return false;
        };
        match self.check(
            pending.kind,
            key,
            pending.window,
            surface,
            pending.op == Op::Perform,
        ) {
            Ok(()) => true,
            Err(denial) => {
                if let Denial::Window(reason) = denial {
                    self.queue(
                        pending.consumer,
                        ConsumerEvent::Denied {
                            window: pending.window,
                            reason,
                        },
                    );
                }
                self.queue(
                    pending.consumer,
                    ConsumerEvent::Result {
                        serial,
                        outcome: OUTCOME_DENIED,
                    },
                );
                false
            }
        }
    }

    pub(crate) fn deliver_snapshot(
        &mut self,
        pending: &Pending,
        result: Result<Rebuilt, RebuildError>,
        surfaces: &[SurfaceSnapshot],
    ) {
        self.note_reading(pending.kind, Instant::now());
        // Whoever read it, a window whose content is private as a whole is
        // remembered and never shown to the agent again (L2).
        let private = match &result {
            Ok(rebuilt) => rebuilt.root_private,
            Err(error) => *error == RebuildError::Private,
        };
        if private
            && self.window_keys.contains_key(&pending.window)
            && self.private_windows.insert(pending.window)
        {
            self.wake.extend(self.consumers.keys().copied());
        }
        if !self.recheck(pending, surfaces) {
            self.refresh_reading();
            return;
        }
        let serial = pending.consumer_serial;
        let event = match result {
            Ok(rebuilt) => {
                if let Some(consumer) = self.consumers.get_mut(&pending.consumer) {
                    consumer
                        .tables
                        .retain(|table| table.window != pending.window);
                    if consumer.tables.len() == MAX_ACTION_TABLES {
                        consumer.tables.pop_front();
                    }
                    consumer.tables.push_back(ActionTable {
                        window: pending.window,
                        generation: rebuilt.generation,
                        actions: rebuilt.table,
                    });
                }
                ConsumerEvent::Snapshot {
                    serial,
                    window: pending.window,
                    file: rebuilt.file,
                    size: rebuilt.size,
                }
            }
            Err(RebuildError::Private) => {
                self.queue(
                    pending.consumer,
                    ConsumerEvent::Denied {
                        window: pending.window,
                        reason: REASON_PRIVATE,
                    },
                );
                ConsumerEvent::Result {
                    serial,
                    outcome: OUTCOME_DENIED,
                }
            }
            Err(_) => ConsumerEvent::Result {
                serial,
                outcome: OUTCOME_INVALID,
            },
        };
        self.queue(pending.consumer, event);
        self.refresh_reading();
    }

    pub(crate) fn deliver_performed(
        &mut self,
        pending: &Pending,
        performed: u32,
        surfaces: &[SurfaceSnapshot],
    ) {
        if !self.recheck(pending, surfaces) {
            return;
        }
        let outcome = match performed {
            PERFORMED_OK => OUTCOME_OK,
            PERFORMED_UNKNOWN => OUTCOME_UNKNOWN,
            _ => OUTCOME_REFUSED,
        };
        self.queue(
            pending.consumer,
            ConsumerEvent::Result {
                serial: pending.consumer_serial,
                outcome,
            },
        );
    }

    /// An app reported that a surface's tree changed (already limited to
    /// once per commit by its client thread). Forwarded at most once per
    /// [`CHANGE_INTERVAL`] per window, coalesced per consumer. Returns
    /// whether the change was held for later ([`Self::flush_changes`]).
    pub(crate) fn provider_changed(&mut self, client: u64, surface: u32, now: Instant) -> bool {
        if self.gate_closed {
            return false;
        }
        let Some(record) = self
            .clients
            .get_mut(&client)
            .filter(|r| r.subscribed.contains_key(&surface))
        else {
            return false;
        };
        let Some(&window) = self.windows.get(&(client, surface)) else {
            return false;
        };
        if let Some(gate) = record.changes.get_mut(&surface)
            && now < gate.last + CHANGE_INTERVAL
        {
            gate.held = true;
            return true;
        }
        record.changes.insert(
            surface,
            ChangeGate {
                last: now,
                held: false,
            },
        );
        self.forward_change(window);
        false
    }

    /// Forwards held changes whose interval ended. Returns whether any is
    /// still held.
    pub(crate) fn flush_changes(&mut self, client: u64, now: Instant) -> bool {
        let Some(record) = self.clients.get_mut(&client) else {
            return false;
        };
        let mut due = Vec::new();
        let mut still_held = false;
        for (&surface, gate) in &mut record.changes {
            if !gate.held {
                continue;
            }
            if now >= gate.last + CHANGE_INTERVAL {
                gate.held = false;
                gate.last = now;
                due.push(surface);
            } else {
                still_held = true;
            }
        }
        if !self.gate_closed {
            for surface in due {
                if let Some(&window) = self.windows.get(&(client, surface)) {
                    self.forward_change(window);
                }
            }
        }
        still_held
    }

    /// When the app thread must flush a held change, if one is held.
    pub(crate) fn change_deadline(&self, client: u64) -> Option<Instant> {
        self.clients
            .get(&client)?
            .changes
            .values()
            .filter(|gate| gate.held)
            .map(|gate| gate.last + CHANGE_INTERVAL)
            .min()
    }

    fn forward_change(&mut self, window: WindowId) {
        for (&id, consumer) in &mut self.consumers {
            if consumer.subscriptions.contains(&window) && consumer.queued_changes.insert(window) {
                consumer.events.push_back(ConsumerEvent::Changed(window));
                self.wake.insert(id);
            }
        }
    }

    /// Answers `client`'s requests whose deadline passed with `timeout`.
    pub(crate) fn expire(&mut self, client: u64, now: Instant) {
        let due: Vec<(u64, u32)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.consumer == client && p.deadline <= now)
            .map(|(&key, _)| key)
            .collect();
        for key in due {
            self.cancel(key, OUTCOME_TIMEOUT);
        }
        self.refresh_reading_at(now);
    }

    /// The earliest deadline among `client`'s pending requests. `None` when
    /// nothing is pending, so an idle consumer thread arms no timer.
    pub(crate) fn next_deadline(&self, client: u64) -> Option<Instant> {
        self.pending
            .values()
            .filter(|p| p.consumer == client)
            .map(|p| p.deadline)
            .min()
    }

    /// Ends a pending request: its event is taken back from the app's queue
    /// if not sent yet (M2), its serial is remembered as expired, and the
    /// consumer is answered `outcome`.
    fn cancel(&mut self, key: (u64, u32), outcome: u32) {
        let Some(pending) = self.pending.remove(&key) else {
            return;
        };
        if let Some(record) = self.clients.get_mut(&pending.provider) {
            record.events.retain(|event| event.serial() != key.1);
            record.expire(key.1);
        }
        self.queue(
            pending.consumer,
            ConsumerEvent::Result {
                serial: pending.consumer_serial,
                outcome,
            },
        );
    }

    fn queue(&mut self, client: u64, event: ConsumerEvent) {
        if let Some(consumer) = self.consumers.get_mut(&client) {
            consumer.events.push_back(event);
            self.wake.insert(client);
        }
    }

    fn end_subscription(&mut self, client: u64, window: WindowId) {
        let Some(consumer) = self.consumers.get_mut(&client) else {
            return;
        };
        if !consumer.subscriptions.remove(&window) {
            return;
        }
        if consumer.queued_changes.remove(&window) {
            consumer
                .events
                .retain(|event| !matches!(event, ConsumerEvent::Changed(w) if *w == window));
        }
        let Some(&(owner, surface)) = self.window_keys.get(&window) else {
            return;
        };
        if let Some(record) = self.clients.get_mut(&owner)
            && let Some(count) = record.subscribed.get_mut(&surface)
        {
            *count -= 1;
            if *count == 0 {
                record.subscribed.remove(&surface);
                record.changes.remove(&surface);
            }
            self.wake.insert(owner);
        }
    }

    fn remove_consumer(&mut self, client: u64) {
        let windows: Vec<WindowId> = self
            .consumers
            .get(&client)
            .map(|c| c.subscriptions.iter().copied().collect())
            .unwrap_or_default();
        for window in windows {
            self.end_subscription(client, window);
        }
        let keys: Vec<(u64, u32)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.consumer == client)
            .map(|(&key, _)| key)
            .collect();
        for key in keys {
            // Taken back from the app's queue too (M2): a switched-off
            // consumer's action never runs.
            self.cancel(key, OUTCOME_DENIED);
        }
        self.consumers.remove(&client);
    }

    fn note_reading(&mut self, kind: ConsumerKind, now: Instant) {
        let until = now + self.latch;
        let slot = &mut self.reading_until[kind.index()];
        if slot.is_none_or(|at| at < until) {
            *slot = Some(until);
        }
    }

    fn refresh_reading(&mut self) {
        self.refresh_reading_at(Instant::now());
    }

    /// I8: which kinds read anything: subscriptions, pending requests, an
    /// agent connected while windows are served (it receives the window
    /// list), or activity within [`READING_LATCH`].
    fn refresh_reading_at(&mut self, now: Instant) {
        let mut kinds = 0;
        for slot in &mut self.reading_until {
            if slot.is_some_and(|at| at <= now) {
                *slot = None;
            }
        }
        for kind in ConsumerKind::ALL {
            if self.reading_until[kind.index()].is_some() {
                kinds |= kind.reading_bit();
            }
        }
        for (id, consumer) in &self.consumers {
            if !consumer.subscriptions.is_empty()
                || (consumer.kind == ConsumerKind::Agent && consumer.hello && !self.gate_closed)
                || self.pending.values().any(|p| p.consumer == *id)
            {
                kinds |= consumer.kind.reading_bit();
            }
        }
        if kinds != self.reading {
            self.reading = kinds;
            self.wake.insert(self.shell_client);
        }
    }
}

/// Per-connection broker state, owned by the client's thread.
pub(crate) struct A11yConn {
    pub(crate) hub: SharedHub,
    /// Set only on connections the compositor created for a consumer.
    pub(crate) kind: Option<ConsumerKind>,
    pub(crate) hello: bool,
    pub(crate) windows_sent: HashMap<WindowId, WindowView>,
    /// `u64::MAX` until the first `focus` event.
    pub(crate) focus_sent: WindowId,
    /// The `a11y_reading` kinds last sent to the shell.
    pub(crate) reading_sent: u32,
    /// `changed` requests per surface since its last commit.
    pub(crate) changed: HashMap<u32, u32>,
    /// The broker holds a rate-limited `changed` of this app (M6).
    pub(crate) changes_held: bool,
}

impl A11yConn {
    pub(crate) fn new(hub: SharedHub) -> Self {
        Self {
            hub,
            kind: None,
            hello: false,
            windows_sent: HashMap::new(),
            focus_sent: u64::MAX,
            reading_sent: 0,
            changed: HashMap::new(),
            changes_held: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_wayland::a11y::{A11yNode, A11ySnapshot, Rect, Role};

    fn surface(client: u64, id: u32, app_id: &str) -> SurfaceSnapshot {
        SurfaceSnapshot {
            client_id: client,
            surface_id: id,
            width: 10,
            height: 10,
            buffer_size: (10, 10),
            pixels: vec![0; 100].into(),
            title: format!("{app_id} window"),
            app_id: app_id.into(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 0,
            y: 0,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: Default::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        }
    }

    fn node(id: u64, states: StateFlags, actions: ActionFlags, value: Option<&str>) -> A11yNode {
        A11yNode {
            selection: None,
            id,
            role: Role::Button,
            label: format!("node {id}"),
            value: value.map(str::to_owned),
            rect: Rect::default(),
            states,
            actions,
            children: Vec::new(),
        }
    }

    fn sealed(snapshot: &A11ySnapshot) -> (File, u32) {
        let bytes = codec::encode(snapshot).unwrap();
        (
            crystal_sys::shm::sealed_memfd("test", &bytes).unwrap(),
            bytes.len() as u32,
        )
    }

    fn results(hub: &mut A11yHub, client: u64) -> Vec<(u32, u32)> {
        hub.take_consumer_events(client)
            .into_iter()
            .filter_map(|event| match event {
                ConsumerEvent::Result { serial, outcome } => Some((serial, outcome)),
                _ => None,
            })
            .collect()
    }

    const APP: u64 = 5;
    const SHELL: u64 = u64::MAX;

    fn hub_with_window(policy: A11yPolicy, crystal_app: bool) -> (A11yHub, Vec<SurfaceSnapshot>) {
        let mut hub = A11yHub::new(None, SHELL);
        hub.set_policy(policy, &[]);
        hub.register_client(APP, false, crystal_app, false);
        hub.register_client(SHELL, true, true, false);
        hub.provider_bound(APP);
        hub.provider_bound(SHELL);
        hub.window_mapped(APP, 3, SurfaceKind::Application);
        let mut shell = surface(SHELL, 4, "crystal.shell");
        shell.kind = SurfaceKind::Panel;
        hub.window_mapped(SHELL, 4, SurfaceKind::Panel);
        (hub, vec![surface(APP, 3, "crystal.onyx"), shell])
    }

    fn agent_policy(act: bool) -> A11yPolicy {
        A11yPolicy {
            screen_reader: true,
            assistant: AssistantSettings {
                enabled: true,
                act,
                ..AssistantSettings::default()
            },
        }
    }

    fn reader_policy() -> A11yPolicy {
        A11yPolicy {
            screen_reader: true,
            ..A11yPolicy::default()
        }
    }

    fn consumer(hub: &mut A11yHub, kind: ConsumerKind) -> u64 {
        let id = hub.register_consumer(kind);
        hub.consumer_hello(id);
        id
    }

    fn perform_request(node: u64, generation: u64, action: Action) -> PerformRequest {
        PerformRequest {
            node,
            generation,
            action,
            value: String::new(),
        }
    }

    /// Asks for a snapshot of window 1 and answers it with `snapshot`.
    fn deliver(
        hub: &mut A11yHub,
        consumer: u64,
        kind: ConsumerKind,
        serial: u32,
        snapshot: &A11ySnapshot,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
    ) -> Vec<ConsumerEvent> {
        hub.consumer_snapshot(consumer, serial, 1, surfaces, now);
        let (_, events) = hub.take_provider_events(APP);
        let [ProviderEvent::SnapshotRequest { serial: asked, .. }] = events[..] else {
            panic!("{events:?}");
        };
        let (file, size) = sealed(snapshot);
        let Answer::Pending(pending) = hub.take_answer(APP, asked, Op::Snapshot) else {
            panic!("not pending");
        };
        hub.deliver_snapshot(&pending, rebuild(&file, size, kind), surfaces);
        hub.take_consumer_events(consumer)
    }

    fn button_tree(generation: u64) -> A11ySnapshot {
        let mut root = node(1, StateFlags::NONE, ActionFlags::NONE, None);
        root.children = vec![1, 2];
        A11ySnapshot {
            generation,
            truncated: false,
            nodes: vec![
                root,
                node(
                    2,
                    StateFlags::NONE,
                    ActionFlags::ACTIVATE.union(ActionFlags::FOCUS),
                    None,
                ),
                node(
                    3,
                    StateFlags::SECRET.union(StateFlags::FOCUSED),
                    ActionFlags::ACTIVATE
                        .union(ActionFlags::SET_VALUE)
                        .union(ActionFlags::FOCUS),
                    Some("hunter2"),
                ),
            ],
        }
    }

    #[test]
    fn crystal_app_is_a_sibling_executable_never_an_app_id() {
        let dir = Path::new("/opt/crystal/bin");
        assert!(is_sibling(dir, Some("/opt/crystal/bin/crystal-onyx")));
        assert!(!is_sibling(dir, Some("/opt/crystal/bin/sub/crystal-onyx")));
        assert!(!is_sibling(dir, Some("/tmp/crystal-onyx")));
        assert!(!is_sibling(dir, Some("crystal-onyx")));
        assert!(!is_sibling(dir, None));
    }

    /// H1: a user-writable install (the test binary lives in the user's
    /// target directory) makes no Crystal apps and spawns no consumer,
    /// unless the install check is explicitly off.
    #[test]
    fn crystal_apps_and_consumers_need_a_root_owned_install() {
        if crystal_sys::process::user_id() == 0 {
            return; // root owns the build tree too
        }
        let exe = std::env::current_exe().unwrap();
        let exe_str = exe.to_str().unwrap();
        assert!(!install_is_trusted(&exe), "test binary is not root-owned");
        assert_eq!(trusted_directory(false), None);
        assert_eq!(trusted_directory(true), own_directory());

        let mut hub = A11yHub::new(own_directory(), SHELL);
        hub.set_insecure_install(false);
        assert!(!hub.is_crystal_executable(Some(exe_str)));
        hub.set_insecure_install(true);
        assert!(hub.is_crystal_executable(Some(exe_str)));
        hub.set_crystal_dir(None);
        assert!(!hub.is_crystal_executable(Some(exe_str)));

        // A consumer binary dropped next to a user-owned compositor.
        let dir = std::env::temp_dir().join(format!("crystal-h1-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("crystal-comp");
        std::fs::write(&own, b"").unwrap();
        std::fs::write(dir.join("crystal-reader"), b"#!/bin/sh\n").unwrap();
        let error = consumer_executable(&own, ConsumerKind::ScreenReader, false).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            consumer_executable(&own, ConsumerKind::Agent, false)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            consumer_executable(&own, ConsumerKind::ScreenReader, true).unwrap(),
            dir.join("crystal-reader")
        );
        assert!(consumer_executable(Path::new("crystal-comp"), ConsumerKind::Agent, true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn consumers_inherit_only_an_allowlisted_environment() {
        let inherited = [
            ("HOME", "/home/u"),
            ("LANG", "en_GB.UTF-8"),
            ("LC_TIME", "C"),
            ("LC_lower", "x"),
            ("LD_PRELOAD", "/tmp/hook.so"),
            ("LD_LIBRARY_PATH", "/tmp"),
            ("PATH", "/tmp/evil:/usr/bin"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("CRYSTAL_A11Y_FD", "7"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let env = consumer_environment(ConsumerKind::Agent, inherited);
        let get = |name: &str| {
            env.iter()
                .filter(|(k, _)| k == name)
                .map(|(_, v)| v.to_str().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(get("HOME"), ["/home/u"]);
        assert_eq!(get("LC_TIME"), ["C"]);
        assert_eq!(get("XDG_RUNTIME_DIR"), ["/run/user/1000"]);
        for dropped in [
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "WAYLAND_DISPLAY",
            "LC_lower",
        ] {
            assert!(get(dropped).is_empty(), "{dropped} inherited");
        }
        assert_eq!(get("PATH"), [CONSUMER_PATH]);
        assert_eq!(get("CRYSTAL_A11Y_FD"), ["3"]);
        assert_eq!(get("CRYSTAL_A11Y_KIND"), ["agent"]);
    }

    #[test]
    fn window_text_loses_controls_bidi_and_invisibles_and_is_bounded() {
        assert_eq!(clean_text("a\u{202E}b\tc\u{7}"), "ab c");
        assert_eq!(
            clean_text("Pay\u{200B}Pal\u{FEFF}\u{E0041}\u{2028}x"),
            "PayPal x"
        );
        assert_eq!(clean_text(&"é".repeat(4000)).len(), MAX_STRING_BYTES);
    }

    #[test]
    fn agent_policy_matrix() {
        let now = Instant::now();
        // Disabled assistant: nothing visible, every window unknown.
        let (mut hub, surfaces) = hub_with_window(A11yPolicy::default(), true);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let (views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert!(views.is_empty());
        hub.consumer_snapshot(agent, 1, 1, &surfaces, now);
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Result {
                serial: 1,
                outcome: OUTCOME_UNKNOWN
            }]
        ));

        // Enabled, but the app is not one of Crystal's (whatever its app_id).
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), false);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        assert!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );
        hub.consumer_subscribe(agent, 1, true, &surfaces, now);
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Removed(1)]
        ));

        // A Crystal app is readable; the shell never is.
        let (mut hub, surfaces) = hub_with_window(agent_policy(false), true);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let (views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert_eq!(views.iter().map(|v| v.id).collect::<Vec<_>>(), [1]);
        hub.consumer_snapshot(agent, 2, 2, &surfaces, now);
        assert_eq!(results(&mut hub, agent), [(2, OUTCOME_UNKNOWN)]);
        // act = false: no perform, even on a readable window.
        hub.consumer_perform(
            agent,
            3,
            1,
            perform_request(7, 0, Action::Activate),
            &surfaces,
            now,
        );
        assert_eq!(results(&mut hub, agent), [(3, OUTCOME_DENIED)]);

        // deny_apps wins over Crystal's own apps.
        let mut policy = agent_policy(true);
        policy.assistant.deny_apps = vec!["CRYSTAL.ONYX".into()];
        let (mut hub, surfaces) = hub_with_window(policy, true);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        assert!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );
    }

    /// L3: hidden and nonexistent windows answer the same.
    #[test]
    fn hidden_windows_are_indistinguishable_from_missing_ones() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), false);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        for window in [1, 2, 999] {
            hub.consumer_snapshot(agent, 7, window, &surfaces, now);
            hub.consumer_perform(
                agent,
                8,
                window,
                perform_request(2, 0, Action::Activate),
                &surfaces,
                now,
            );
            hub.consumer_subscribe(agent, window, true, &surfaces, now);
            let events: Vec<String> = hub
                .take_consumer_events(agent)
                .iter()
                .map(|event| format!("{event:?}").replace(&format!("({window})"), "(_)"))
                .collect();
            assert_eq!(
                events,
                [
                    "Result { serial: 7, outcome: 3 }",
                    "Result { serial: 8, outcome: 3 }",
                    "Removed(_)",
                ],
                "window {window}"
            );
        }
    }

    #[test]
    fn perform_needs_an_action_the_latest_snapshot_offered() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), true);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        // No snapshot yet: denied.
        hub.consumer_perform(
            agent,
            1,
            1,
            perform_request(2, 1, Action::Activate),
            &surfaces,
            now,
        );
        assert_eq!(results(&mut hub, agent), [(1, OUTCOME_DENIED)]);
        let tree = button_tree(1);
        let events = deliver(
            &mut hub,
            agent,
            ConsumerKind::Agent,
            2,
            &tree,
            &surfaces,
            now,
        );
        let [
            ConsumerEvent::Snapshot {
                serial: 2,
                ref file,
                size,
                ..
            },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        let delivered = codec::decode(
            &crystal_sys::shm::read_sealed(file, size as usize, MAX_SNAPSHOT_BYTES).unwrap(),
        )
        .unwrap();
        // M4: the agent can never move focus, and never learns whether a
        // secret field has it.
        assert!(
            delivered
                .nodes
                .iter()
                .all(|n| !n.actions.contains(ActionFlags::FOCUS))
        );
        let secret = delivered.nodes.iter().find(|n| n.id == 3).unwrap();
        assert!(!secret.states.contains(StateFlags::FOCUSED));
        assert_eq!(secret.value, None);

        let perform = |hub: &mut A11yHub, serial, node, generation, action| {
            hub.consumer_perform(
                agent,
                serial,
                1,
                perform_request(node, generation, action),
                &surfaces,
                now,
            );
            results(hub, agent)
        };
        // The offered action goes through to the app, with the generation.
        assert!(perform(&mut hub, 3, 2, 1, Action::Activate).is_empty());
        let (_, events) = hub.take_provider_events(APP);
        assert!(matches!(
            events[..],
            [ProviderEvent::Perform {
                node: 2,
                generation: 1,
                action: 1,
                ..
            }]
        ));
        // Not offered, unknown, focus, and secret nodes are denied for the
        // agent.
        assert_eq!(
            perform(&mut hub, 4, 2, 1, Action::LongPress),
            [(4, OUTCOME_DENIED)]
        );
        assert_eq!(
            perform(&mut hub, 5, 9, 1, Action::Activate),
            [(5, OUTCOME_DENIED)]
        );
        assert_eq!(
            perform(&mut hub, 6, 3, 1, Action::Activate),
            [(6, OUTCOME_DENIED)]
        );
        assert_eq!(
            perform(&mut hub, 7, 2, 1, Action::Focus),
            [(7, OUTCOME_DENIED)]
        );
        // M1: a perform against another snapshot's generation is refused
        // before it reaches the app.
        assert_eq!(
            perform(&mut hub, 8, 2, 2, Action::Activate),
            [(8, OUTCOME_REFUSED)]
        );
        assert!(hub.take_provider_events(APP).1.is_empty());

        // The screen reader keeps focus.
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        deliver(
            &mut hub,
            reader,
            ConsumerKind::ScreenReader,
            9,
            &tree,
            &surfaces,
            now,
        );
        hub.consumer_perform(
            reader,
            10,
            1,
            perform_request(2, 1, Action::Focus),
            &surfaces,
            now,
        );
        assert!(results(&mut hub, reader).is_empty());
    }

    #[test]
    fn rebuild_rejects_unsealed_oversized_and_malformed_snapshots() {
        let snapshot = A11ySnapshot {
            generation: 0,
            truncated: false,
            nodes: vec![node(1, StateFlags::NONE, ActionFlags::NONE, None)],
        };
        let bytes = codec::encode(&snapshot).unwrap();
        let plain = crystal_sys::shm::sealable_memfd("plain").unwrap();
        crystal_sys::fs::FileExt::write_all_at(&plain, &bytes, 0).unwrap();
        assert_eq!(
            rebuild(&plain, bytes.len() as u32, ConsumerKind::ScreenReader).unwrap_err(),
            RebuildError::Unsealed
        );
        let (file, size) = sealed(&snapshot);
        assert_eq!(
            rebuild(&file, size + 1, ConsumerKind::ScreenReader).unwrap_err(),
            RebuildError::TooLarge
        );
        assert_eq!(
            rebuild(
                &file,
                MAX_SNAPSHOT_BYTES as u32 + 1,
                ConsumerKind::ScreenReader
            )
            .unwrap_err(),
            RebuildError::TooLarge
        );
        let garbage = crystal_sys::shm::sealed_memfd("garbage", b"CA11 not a tree").unwrap();
        assert_eq!(
            rebuild(&garbage, 15, ConsumerKind::ScreenReader).unwrap_err(),
            RebuildError::Invalid
        );
        assert!(rebuild(&file, size, ConsumerKind::ScreenReader).is_ok());
    }

    #[test]
    fn deadlines_exist_only_while_requests_are_pending() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(reader_policy(), false);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        assert_eq!(hub.next_deadline(reader), None);
        hub.consumer_snapshot(reader, 9, 1, &surfaces, now);
        // The app's thread sends the request before it times out.
        let (_, events) = hub.take_provider_events(APP);
        assert_eq!(hub.next_deadline(reader), Some(now + REQUEST_TIMEOUT));
        assert_eq!(
            hub.reading_kinds_at(now),
            ConsumerKind::ScreenReader.reading_bit()
        );
        hub.expire(reader, now);
        assert!(results(&mut hub, reader).is_empty());
        hub.expire(reader, now + REQUEST_TIMEOUT);
        assert_eq!(results(&mut hub, reader), [(9, OUTCOME_TIMEOUT)]);
        assert_eq!(hub.next_deadline(reader), None);
        assert_eq!(hub.reading_kinds_at(now + READING_LATCH), 0);
        assert_eq!(hub.reading_deadline(), None);
        // The late answer is dropped quietly, not a protocol error.
        let [ProviderEvent::SnapshotRequest { serial, .. }] = events[..] else {
            panic!("{events:?}");
        };
        assert!(matches!(
            hub.take_answer(APP, serial, Op::Snapshot),
            Answer::Expired
        ));
        // Another client cannot answer it either.
        assert!(matches!(
            hub.take_answer(SHELL, serial, Op::Snapshot),
            Answer::Bad
        ));
    }

    /// M3: one-off reads and actions keep the indicator on for the latch,
    /// with a deadline only while latched; a connected agent counts while
    /// windows are served.
    fn lock_tree(status: &str) -> codec::A11ySnapshot {
        let mut root = node(0, StateFlags::NONE, ActionFlags::NONE, None);
        root.children = vec![1, 2];
        let mut password = node(
            3,
            StateFlags::SECRET.union(StateFlags::FOCUSED),
            ActionFlags::NONE,
            None,
        );
        password.role = Role::TextField;
        let mut line = node(4, StateFlags::LIVE, ActionFlags::NONE, Some(status));
        line.role = Role::Label;
        codec::A11ySnapshot {
            generation: 0,
            truncated: false,
            nodes: vec![root, password, line],
        }
    }

    /// The lock screen is one window, served by the compositor itself to
    /// screen readers only, only while locked with the output on; its
    /// changes reach subscribers only when the tree really changed.
    #[test]
    fn the_lock_screen_is_read_only_by_the_screen_reader() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), true);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        hub.set_gate(true, true);
        hub.set_lock_tree(Some(lock_tree("")));
        assert!(
            hub.reader_listening(),
            "reader keys work on the lock screen"
        );
        let (views, focused) = hub.consumer_windows(reader, &surfaces, None).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(
            (views[0].title.as_str(), views[0].id),
            (LOCK_TITLE, focused)
        );
        let lock = focused;
        let (agent_views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert!(
            agent_views.is_empty(),
            "the agent never sees the lock screen"
        );
        hub.take_consumer_events(agent);
        hub.consumer_snapshot(agent, 1, lock, &surfaces, now);
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Result {
                outcome: OUTCOME_UNKNOWN,
                ..
            }]
        ));
        hub.take_consumer_events(reader);
        hub.consumer_subscribe(reader, lock, true, &surfaces, now);
        hub.consumer_snapshot(reader, 2, lock, &surfaces, now);
        let events = hub.take_consumer_events(reader);
        let [ConsumerEvent::Snapshot { file, size, .. }] = &events[..] else {
            panic!("{events:?}");
        };
        let bytes =
            crystal_sys::shm::read_sealed(file, *size as usize, MAX_SNAPSHOT_BYTES).unwrap();
        let tree = codec::decode(&bytes).unwrap();
        assert_eq!(tree.nodes.len(), 3);
        hub.consumer_perform(
            reader,
            3,
            lock,
            perform_request(3, 1, Action::Focus),
            &surfaces,
            now,
        );
        assert!(matches!(
            hub.take_consumer_events(reader)[..],
            [ConsumerEvent::Result {
                outcome: OUTCOME_DENIED,
                ..
            }]
        ));
        // The same tree sends nothing; a new status line sends one change.
        hub.set_lock_tree(Some(lock_tree("")));
        assert!(hub.take_consumer_events(reader).is_empty());
        hub.set_lock_tree(Some(lock_tree("Wrong password")));
        assert!(matches!(
            hub.take_consumer_events(reader)[..],
            [ConsumerEvent::Changed(window)] if window == lock
        ));
        // Blanked: nothing, and no reader keys.
        hub.set_gate(true, false);
        assert!(!hub.reader_listening());
        assert!(
            hub.consumer_windows(reader, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );
        hub.set_gate(true, true);
        // Unlocked: the lock window is gone and the desktop is back.
        hub.set_gate(false, true);
        hub.set_lock_tree(None);
        let (views, _) = hub.consumer_windows(reader, &surfaces, None).unwrap();
        assert!(views.iter().all(|view| view.id != lock));
        assert!(!views.is_empty());
        hub.consumer_snapshot(reader, 4, lock, &surfaces, now);
        assert!(matches!(
            hub.take_consumer_events(reader).last(),
            Some(ConsumerEvent::Result {
                outcome: OUTCOME_UNKNOWN,
                ..
            })
        ));
    }

    /// Reader keys go to screen readers that said hello, only while
    /// switched on and unlocked, and at most MAX_QUEUED_COMMANDS deep.
    #[test]
    fn reader_commands_reach_only_listening_screen_readers() {
        let (mut hub, _) = hub_with_window(agent_policy(true), true);
        let commands = |hub: &mut A11yHub, id| {
            hub.take_consumer_events(id)
                .into_iter()
                .filter(|event| matches!(event, ConsumerEvent::Command(_)))
                .count()
        };
        assert!(!hub.reader_listening());
        let silent = hub.register_consumer(ConsumerKind::ScreenReader);
        assert!(!hub.reader_listening(), "no hello yet");
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        assert!(hub.reader_listening());
        for _ in 0..MAX_QUEUED_COMMANDS + 5 {
            hub.reader_command(COMMAND_NEXT);
        }
        assert_eq!(commands(&mut hub, reader), MAX_QUEUED_COMMANDS);
        assert_eq!(commands(&mut hub, agent), 0);
        assert_eq!(commands(&mut hub, silent), 0);
        hub.set_gate(true, true);
        assert!(!hub.reader_listening());
        hub.reader_command(COMMAND_NEXT);
        assert_eq!(commands(&mut hub, reader), 0);
        hub.set_gate(false, true);
        hub.set_policy(
            A11yPolicy {
                screen_reader: false,
                ..agent_policy(true)
            },
            &[],
        );
        assert!(!hub.reader_listening(), "switched off");
    }

    #[test]
    fn the_reading_indicator_latches_and_counts_actions_and_the_agent() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), true);
        assert_eq!(hub.reading_kinds_at(now), 0);
        assert_eq!(hub.reading_deadline(), None);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        assert_eq!(hub.reading_kinds_at(now), 0, "a connected reader alone");
        let tree = button_tree(1);
        deliver(
            &mut hub,
            reader,
            ConsumerKind::ScreenReader,
            1,
            &tree,
            &surfaces,
            now,
        );
        // The snapshot is answered at once, yet the indicator stays on.
        let bit = ConsumerKind::ScreenReader.reading_bit();
        assert_eq!(hub.reading_kinds_at(now + Duration::from_secs(1)), bit);
        assert!(hub.reading_deadline().is_some());
        let later = Instant::now() + READING_LATCH;
        assert_eq!(hub.reading_kinds_at(later), 0);
        assert_eq!(hub.reading_deadline(), None);
        // A perform counts too.
        hub.consumer_perform(
            reader,
            2,
            1,
            perform_request(2, 1, Action::Activate),
            &surfaces,
            later,
        );
        assert_eq!(hub.reading_kinds_at(later), bit);
        // A connected agent receives the window list: it reads.
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let both = bit | ConsumerKind::Agent.reading_bit();
        assert_eq!(hub.reading_kinds_at(later), both);
        hub.set_gate(true, true);
        hub.client_gone(agent);
        assert_eq!(hub.reading_kinds_at(later + READING_LATCH), 0);
    }

    #[test]
    fn closing_the_gate_ends_subscriptions_and_pending_requests() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(reader_policy(), false);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        hub.consumer_subscribe(reader, 1, true, &surfaces, now);
        hub.consumer_snapshot(reader, 4, 1, &surfaces, now);
        assert_eq!(hub.take_provider_events(APP).0, [(3, true)]);
        hub.set_gate(true, true);
        let events = hub.take_consumer_events(reader);
        assert!(events.iter().any(|e| matches!(
            e,
            ConsumerEvent::Denied {
                window: 1,
                reason: REASON_LOCKED
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            ConsumerEvent::Result {
                serial: 4,
                outcome: OUTCOME_DENIED
            }
        )));
        assert_eq!(hub.take_provider_events(APP).0, [(3, false)]);
        assert_eq!(hub.reading_kinds_at(now + READING_LATCH), 0);
        assert!(
            hub.consumer_windows(reader, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );
        hub.consumer_subscribe(reader, 1, true, &surfaces, now);
        assert!(matches!(
            hub.take_consumer_events(reader)[..],
            [ConsumerEvent::Removed(1)]
        ));
        // Blanked or an inactive VT closes it the same way.
        hub.set_gate(false, true);
        assert_eq!(
            hub.consumer_windows(reader, &surfaces, None)
                .unwrap()
                .0
                .len(),
            2
        );
        hub.set_gate(false, false);
        assert!(
            hub.consumer_windows(reader, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );
    }

    /// M2 (and L8): an action cancelled by the lock, by switching the
    /// consumer off, by unmapping, or by a policy change never reaches the
    /// app, and a snapshot rebuilt before the lock is not delivered after.
    #[test]
    fn cancelled_requests_are_taken_back_from_the_app() {
        type Cancel = fn(&mut A11yHub, u64, &[SurfaceSnapshot]);
        let now = Instant::now();
        let tree = button_tree(1);
        let perform = |hub: &mut A11yHub, agent, serial, surfaces: &[SurfaceSnapshot]| {
            hub.consumer_perform(
                agent,
                serial,
                1,
                perform_request(2, 1, Action::Activate),
                surfaces,
                now,
            );
        };
        let cancels: [(&str, Cancel); 5] = [
            ("lock", |hub, _, _| hub.set_gate(true, true)),
            ("switched off", |hub, _, _| {
                hub.close_consumers(ConsumerKind::Agent);
            }),
            ("disconnect", |hub, agent, _| hub.client_gone(agent)),
            ("unmapped", |hub, _, _| hub.window_gone(APP, 3, true)),
            ("policy", |hub, _, surfaces| {
                let mut policy = agent_policy(true);
                policy.assistant.deny_apps = vec!["crystal.onyx".into()];
                hub.set_policy(policy, surfaces);
            }),
        ];
        for (name, cancel) in cancels {
            let (mut hub, surfaces) = hub_with_window(agent_policy(true), true);
            let agent = consumer(&mut hub, ConsumerKind::Agent);
            deliver(
                &mut hub,
                agent,
                ConsumerKind::Agent,
                1,
                &tree,
                &surfaces,
                now,
            );
            perform(&mut hub, agent, 2, &surfaces);
            cancel(&mut hub, agent, &surfaces);
            let (_, events) = hub.take_provider_events(APP);
            assert!(events.is_empty(), "{name}: {events:?}");
        }

        // A snapshot rebuilt but not yet sent is answered denied instead.
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), true);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        hub.consumer_snapshot(reader, 5, 1, &surfaces, now);
        let (_, events) = hub.take_provider_events(APP);
        let [ProviderEvent::SnapshotRequest { serial, .. }] = events[..] else {
            panic!("{events:?}");
        };
        let (file, size) = sealed(&tree);
        let Answer::Pending(pending) = hub.take_answer(APP, serial, Op::Snapshot) else {
            panic!();
        };
        hub.deliver_snapshot(
            &pending,
            rebuild(&file, size, ConsumerKind::ScreenReader),
            &surfaces,
        );
        hub.set_gate(true, true);
        let events = hub.take_consumer_events(reader);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ConsumerEvent::Snapshot { .. })),
            "{events:?}"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            ConsumerEvent::Result {
                serial: 5,
                outcome: OUTCOME_DENIED
            }
        )));
    }

    /// M2: a policy change drops the action tables and subscriptions of the
    /// windows it blocks, with `denied`.
    #[test]
    fn policy_changes_drop_tables_and_subscriptions_of_blocked_windows() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), true);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        deliver(
            &mut hub,
            agent,
            ConsumerKind::Agent,
            1,
            &button_tree(1),
            &surfaces,
            now,
        );
        hub.consumer_subscribe(agent, 1, true, &surfaces, now);
        assert_eq!(hub.take_provider_events(APP).0, [(3, true)]);
        let mut policy = agent_policy(true);
        policy.assistant.deny_apps = vec!["crystal.onyx".into()];
        hub.set_policy(policy, &surfaces);
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Denied {
                window: 1,
                reason: REASON_POLICY
            }]
        ));
        assert_eq!(hub.take_provider_events(APP).0, [(3, false)]);
        // Allowed again, the old table is gone: perform needs a new snapshot.
        hub.set_policy(agent_policy(true), &surfaces);
        hub.consumer_perform(
            agent,
            2,
            1,
            perform_request(2, 1, Action::Activate),
            &surfaces,
            now,
        );
        assert_eq!(results(&mut hub, agent), [(2, OUTCOME_DENIED)]);
        // act switched off drops tables as well.
        deliver(
            &mut hub,
            agent,
            ConsumerKind::Agent,
            3,
            &button_tree(1),
            &surfaces,
            now,
        );
        hub.set_policy(agent_policy(false), &surfaces);
        hub.set_policy(agent_policy(true), &surfaces);
        hub.consumer_perform(
            agent,
            4,
            1,
            perform_request(2, 1, Action::Activate),
            &surfaces,
            now,
        );
        assert_eq!(results(&mut hub, agent), [(4, OUTCOME_DENIED)]);
    }

    #[test]
    fn pending_requests_are_bounded_per_consumer_and_per_app() {
        let now = Instant::now();
        let (mut hub, mut surfaces) = hub_with_window(reader_policy(), false);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        // M6: one app that never answers holds at most MAX_PENDING_PER_APP.
        for serial in 0..MAX_PENDING_PER_APP as u32 {
            hub.consumer_snapshot(reader, serial, 1, &surfaces, now);
        }
        assert!(results(&mut hub, reader).is_empty());
        hub.consumer_snapshot(reader, 99, 1, &surfaces, now);
        assert_eq!(results(&mut hub, reader), [(99, OUTCOME_BUSY)]);
        // Other apps are still served, up to MAX_PENDING in all.
        let mut window = 2;
        let mut sent = MAX_PENDING_PER_APP;
        for app in 0..8u64 {
            let client = 100 + app;
            hub.register_client(client, false, false, false);
            hub.provider_bound(client);
            hub.window_mapped(client, 1, SurfaceKind::Application);
            surfaces.push(surface(client, 1, "org.example.app"));
            window += 1;
            for _ in 0..MAX_PENDING_PER_APP {
                hub.consumer_snapshot(reader, 1000 + sent as u32, window, &surfaces, now);
                sent += 1;
            }
        }
        let busy = results(&mut hub, reader);
        assert_eq!(busy.len(), sent - MAX_PENDING, "{busy:?}");
        assert!(busy.iter().all(|&(_, outcome)| outcome == OUTCOME_BUSY));
        // Disconnecting the consumer cancels its requests: late answers drop.
        let (_, events) = hub.take_provider_events(APP);
        assert_eq!(events.len(), MAX_PENDING_PER_APP);
        hub.client_gone(reader);
        let ProviderEvent::SnapshotRequest { serial, .. } = events[0] else {
            panic!();
        };
        assert!(matches!(
            hub.take_answer(APP, serial, Op::Snapshot),
            Answer::Expired
        ));
    }

    /// L4: each app counts its own serials, so an app cannot tell how often
    /// other apps are asked.
    #[test]
    fn serials_are_counted_per_app() {
        let now = Instant::now();
        let (mut hub, mut surfaces) = hub_with_window(reader_policy(), false);
        hub.register_client(9, false, false, false);
        hub.provider_bound(9);
        hub.window_mapped(9, 1, SurfaceKind::Application);
        surfaces.push(surface(9, 1, "org.example.other"));
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        for serial in 0..3 {
            hub.consumer_snapshot(reader, serial, 1, &surfaces, now);
        }
        hub.consumer_snapshot(reader, 9, 3, &surfaces, now);
        let (_, events) = hub.take_provider_events(9);
        assert_eq!(
            events,
            [ProviderEvent::SnapshotRequest {
                serial: 1,
                surface: 1
            }]
        );
    }

    /// L5: window ids are 64-bit and never run out.
    #[test]
    fn window_ids_go_past_u32() {
        let (mut hub, mut surfaces) = hub_with_window(reader_policy(), false);
        hub.last_window = u64::from(u32::MAX);
        hub.window_mapped(APP, 8, SurfaceKind::Application);
        surfaces.push(surface(APP, 8, "crystal.onyx"));
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        let (views, _) = hub.consumer_windows(reader, &surfaces, None).unwrap();
        assert!(views.iter().any(|v| v.id == u64::from(u32::MAX) + 1));
    }

    /// M6: forwarded changes are rate-limited per window, with a trailing
    /// deadline only while one is held.
    #[test]
    fn changes_are_rate_limited_per_window() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(reader_policy(), false);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        hub.consumer_subscribe(reader, 1, true, &surfaces, now);
        assert!(!hub.provider_changed(APP, 3, now));
        assert_eq!(hub.change_deadline(APP), None);
        let changed = |hub: &mut A11yHub| {
            hub.take_consumer_events(reader)
                .iter()
                .filter(|e| matches!(e, ConsumerEvent::Changed(1)))
                .count()
        };
        assert_eq!(changed(&mut hub), 1);
        // A burst within the interval is held as one trailing change.
        for step in 1..50 {
            assert!(hub.provider_changed(APP, 3, now + Duration::from_millis(step)));
        }
        assert_eq!(changed(&mut hub), 0);
        assert_eq!(hub.change_deadline(APP), Some(now + CHANGE_INTERVAL));
        assert!(hub.flush_changes(APP, now + Duration::from_millis(60)));
        assert_eq!(changed(&mut hub), 0);
        assert!(!hub.flush_changes(APP, now + CHANGE_INTERVAL));
        assert_eq!(changed(&mut hub), 1);
        assert_eq!(hub.change_deadline(APP), None);
        // Unsubscribed: nothing held, no deadline.
        hub.consumer_subscribe(reader, 1, false, &surfaces, now);
        assert!(!hub.provider_changed(APP, 3, now + CHANGE_INTERVAL * 3));
        assert_eq!(hub.change_deadline(APP), None);
    }

    /// L2: a window whose snapshot is private as a whole, or that its app
    /// declared private, leaves the agent's list for good.
    #[test]
    fn private_windows_are_hidden_from_the_agent() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true), true);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        assert_eq!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .len(),
            1
        );
        let mut root = node(1, StateFlags::NONE, ActionFlags::NONE, None);
        root.children = vec![1];
        let private = A11ySnapshot {
            generation: 1,
            truncated: false,
            nodes: vec![root, node(2, StateFlags::PRIVATE, ActionFlags::NONE, None)],
        };
        // The screen reader reads it, and that is enough to remember it.
        let events = deliver(
            &mut hub,
            reader,
            ConsumerKind::ScreenReader,
            1,
            &private,
            &surfaces,
            now,
        );
        assert!(matches!(events[..], [ConsumerEvent::Snapshot { .. }]));
        assert!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );
        assert_eq!(
            hub.consumer_windows(reader, &surfaces, None)
                .unwrap()
                .0
                .len(),
            2
        );
        // Even a later public snapshot does not bring it back.
        deliver(
            &mut hub,
            reader,
            ConsumerKind::ScreenReader,
            2,
            &button_tree(2),
            &surfaces,
            now,
        );
        assert!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );

        // Declared private by the app before its first commit.
        let (mut hub, mut surfaces) = hub_with_window(agent_policy(true), true);
        hub.provider_set_private(APP, 8);
        hub.window_mapped(APP, 8, SurfaceKind::Application);
        surfaces.push(surface(APP, 8, "crystal.onyx"));
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let ids: Vec<WindowId> = hub
            .consumer_windows(agent, &surfaces, None)
            .unwrap()
            .0
            .iter()
            .map(|v| v.id)
            .collect();
        assert_eq!(ids, [1]);
    }

    /// L7: Settings and the task manager are not in the agent's default
    /// allow-list, even though they are Crystal apps.
    #[test]
    fn sensitive_crystal_apps_need_an_explicit_allow() {
        let (mut hub, mut surfaces) = hub_with_window(agent_policy(true), true);
        hub.register_client(11, false, true, true);
        hub.window_mapped(11, 1, SurfaceKind::Application);
        surfaces.push(surface(11, 1, "crystal.refract"));
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let ids = |hub: &mut A11yHub, surfaces: &[SurfaceSnapshot]| -> Vec<WindowId> {
            hub.consumer_windows(agent, surfaces, None)
                .unwrap()
                .0
                .iter()
                .map(|v| v.id)
                .collect()
        };
        assert_eq!(ids(&mut hub, &surfaces), [1]);
        let mut policy = agent_policy(true);
        policy.assistant.allow_apps = vec!["crystal.refract".into()];
        hub.set_policy(policy, &surfaces);
        assert_eq!(ids(&mut hub, &surfaces), [1, 3]);
        // The screen reader always reads it.
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        assert_eq!(
            hub.consumer_windows(reader, &surfaces, None)
                .unwrap()
                .0
                .len(),
            3
        );
    }
}
