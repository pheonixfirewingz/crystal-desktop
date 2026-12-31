//! The accessibility broker (`plan/accessibility.md`, "Compositor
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
use crystal_sys::fd::OwnedFd;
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
/// Client ids of `crystal-atspi` connections (public clients count up
/// from 1, sandboxed ones from 1 << 48, `crystal-capture` from 1 << 58,
/// `crystal-ime` from 1 << 60).
const BRIDGE_ID_BASE: u64 = 1 << 59;
static NEXT_BRIDGE_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(BRIDGE_ID_BASE);

/// A client id for a new `crystal-atspi` connection.
pub(crate) fn next_bridge_client_id() -> u64 {
    NEXT_BRIDGE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Whether `client` is a connection the compositor made for
/// `crystal-atspi`, the only one offered `crystal_a11y_bridge_v1`.
pub(crate) fn is_bridge_client(client: u64) -> bool {
    (BRIDGE_ID_BASE..BRIDGE_ID_BASE << 1).contains(&client)
}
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

/// Whether `executable` and every directory above it belong to root and are
/// not writable by group or others (`crystal_sys::fs::root_owned_file`), so
/// no process of the session's user can replace it or add a file next to
/// it (H1). `--insecure-dev-consumers` (and `cfg(test)`) skip this check.
pub fn install_is_trusted(executable: &Path) -> bool {
    crystal_sys::fs::root_owned_file(executable).is_ok()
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

/// Surfaces consumers can see as windows: every client's toplevels and popups
/// (menus, dropdowns, popovers), and the trusted peers' shell surfaces
/// (taskbar, panels, notifications, desktop). Subsurfaces are not windows.
fn exposed(kind: SurfaceKind, trusted: bool) -> bool {
    matches!(kind, SurfaceKind::Application | SurfaceKind::Popup)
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
    /// The app whose window was asked about.
    provider: u64,
    /// Who answers: the app's provider, or the AT-SPI bridge for an app
    /// without one. Pending requests are keyed by this and its serial.
    answerer: u64,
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

/// Events for the AT-SPI bridge (`crystal_a11y_bridge_v1`), about windows
/// of apps with no provider of their own. Serials come from the bridge's
/// own counter.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BridgeEvent {
    SnapshotRequest {
        serial: u32,
        window: WindowId,
    },
    Perform {
        serial: u32,
        window: WindowId,
        node: u64,
        generation: u64,
        action: u32,
        value: String,
    },
}

impl BridgeEvent {
    fn serial(&self) -> u32 {
        match self {
            Self::SnapshotRequest { serial, .. } | Self::Perform { serial, .. } => *serial,
        }
    }
}

/// A window the bridge may describe: one of an app with no provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BridgeWindow {
    pub(crate) id: WindowId,
    /// The app's process as the compositor's socket saw it (0: unknown).
    pub(crate) pid: u32,
    pub(crate) app_id: String,
    pub(crate) title: String,
    pub(crate) focused: bool,
    /// Where the window starts in its surface (the client's shadow).
    pub(crate) origin: (i32, i32),
    /// The window's size in logical pixels.
    pub(crate) size: (u32, u32),
}

/// The one `crystal-atspi` connection.
struct Bridge {
    client: u64,
    events: VecDeque<BridgeEvent>,
    last_serial: u32,
    expired: VecDeque<u32>,
    /// Windows the bridge was told `subscribe(window, 1)` for.
    sent: HashSet<WindowId>,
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
    /// The person's answer to `request_access` (a grant value).
    Access(u32),
    /// A finger rests on `window` at surface-local `(x, y)` (screen
    /// reader only, `explore`).
    Explore {
        window: WindowId,
        x: i32,
        y: i32,
    },
    /// A captured key (`key`).
    Key {
        key: u32,
        pressed: bool,
    },
    /// The compositor ended `capture_keys`.
    KeysEnded,
}

/// Captured keys one reader may have queued; more are dropped.
pub const MAX_QUEUED_KEYS: usize = 64;

/// What the screen reader shows over everything (`highlight`, `curtain`),
/// for the compositor's loop to draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReaderOverlay {
    /// The reader's cursor, in output logical pixels: x, y, width, height.
    pub highlight: Option<(i32, i32, u32, u32)>,
    pub curtain: bool,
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
        // A second layer over sanitize: nothing secret carries a value, and
        // only a secret text field takes one (written, never read).
        if node.states.contains(StateFlags::SECRET) {
            node.value = None;
            node.selection = None;
            if !matches!(node.role, codec::Role::TextField | codec::Role::TextArea) {
                node.actions.remove(ActionFlags::SET_VALUE);
            }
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
        .filter(|node| !agent || !node.states.contains(StateFlags::PRIVATE))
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
    /// The peer's process id (0: unknown), for the AT-SPI bridge to match
    /// the app's accessibility connection to its windows.
    pid: u32,
    /// A connection the compositor made for a program whose windows only
    /// the person may answer (`crystal-capture`'s prompts): never the
    /// agent's.
    person_only: bool,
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
    /// Where each surface's window geometry starts in the surface, when
    /// not at its corner (client-drawn shadows), ≤ [`MAX_SURFACE_TITLES`].
    origins: HashMap<u32, (i32, i32)>,
    /// Names a trusted client gave its shell surfaces
    /// (`crystal_shell_v1.set_title`), ≤ [`MAX_SURFACE_TITLES`].
    surface_titles: HashMap<u32, String>,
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
    /// What the person allowed this AI connection session. The screen
    /// reader is switched on in Settings and needs none.
    grant: Grant,
    /// `request_access` came; a second one is a protocol error.
    access_asked: bool,
    /// The AI connection session (0 for the screen reader).
    session: u32,
    /// The AI client's program name, for the prompt (untrusted).
    requester: String,
    /// The AI client's pipes, until they go out as `transport` after hello.
    transport: Option<(OwnedFd, OwnedFd)>,
    /// Screen reader only: the cursor outline, in the window's
    /// surface-local logical pixels.
    highlight: Option<(WindowId, (i32, i32, u32, u32))>,
    /// Screen reader only: the screen curtain is asked for.
    curtain: bool,
    /// Screen reader only: keys go to it, not to apps.
    capture_keys: bool,
}

/// Maximum queued events held for one consumer before flush; prevents a slow
/// or stalled consumer from growing memory without bound.
const MAX_CONSUMER_EVENTS: usize = 256;

impl Consumer {
    /// Queues `event` while keeping `self.events` within
    /// [`MAX_CONSUMER_EVENTS`]. When full, evicts the oldest coalescible
    /// `Changed` notification first; only if none exists does it drop an
    /// older non-`Changed` event (or drop an incoming `Changed`).
    fn push_event(&mut self, event: ConsumerEvent) {
        if self.events.len() >= MAX_CONSUMER_EVENTS {
            if let Some(pos) = self
                .events
                .iter()
                .position(|queued| matches!(queued, ConsumerEvent::Changed(_)))
            {
                if let Some(ConsumerEvent::Changed(window)) = self.events.remove(pos) {
                    self.queued_changes.remove(&window);
                }
            } else if let ConsumerEvent::Changed(window) = event {
                self.queued_changes.remove(&window);
                return;
            } else {
                self.events.pop_front();
            }
        }
        self.events.push_back(event);
    }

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

/// What the person allowed one AI connection session
/// (`crystal_a11y_consumer_v1.grant`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Grant {
    #[default]
    None,
    Read,
    Control,
}

impl Grant {
    pub const fn wire(self) -> u32 {
        match self {
            Self::None => GRANT_NONE,
            Self::Read => GRANT_READ,
            Self::Control => GRANT_CONTROL,
        }
    }

    /// Unknown values grant nothing.
    pub const fn from_wire(value: u32) -> Self {
        match value {
            GRANT_READ => Self::Read,
            GRANT_CONTROL => Self::Control,
            _ => Self::None,
        }
    }
}

/// One AI connection session waiting for the person's answer.
struct Consent {
    session: u32,
    client: u64,
    /// Asked to act as well, and Settings allow it.
    control: bool,
    requester: String,
    /// The shell was told.
    sent: bool,
}

/// One `launch` waiting for the shell.
struct Launch {
    shell_serial: u32,
    client: u64,
    serial: u32,
    app: String,
    sent: bool,
}

/// Prompts waiting at once; more sessions are answered [`Grant::None`].
const MAX_CONSENTS: usize = 4;
/// `launch` requests waiting for the shell; more are answered `busy`.
const MAX_LAUNCHES: usize = 8;

/// The lock screen as a window for the screen reader.
struct LockWindow {
    id: WindowId,
    tree: codec::A11ySnapshot,
}

/// The `app_id` listed for the shell's and the desktop's own surfaces.
pub(crate) const SHELL_APP_ID: &str = "crystal.shell";
/// Most shell surface names kept per trusted client.
const MAX_SURFACE_TITLES: usize = 32;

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
    /// AI connection prompts: asked, shown or about to be, not answered.
    consents: Vec<Consent>,
    /// Sessions whose shown prompt the shell must close.
    consent_cancels: Vec<u32>,
    /// `launch` requests the shell has not answered.
    launches: Vec<Launch>,
    last_launch: u32,
    /// The AT-SPI bridge, while connected.
    bridge: Option<Bridge>,
    /// The listening socket of the session's private AT-SPI bus, handed to
    /// each bridge connection (`bus_socket`).
    bus_socket: Option<OwnedFd>,
    /// `--dev-allow-agent`: grant without a prompt.
    #[cfg(debug_assertions)]
    pub(crate) unasked: bool,
}

impl Default for A11yHub {
    fn default() -> Self {
        Self {
            policy: A11yPolicy::default(),
            gate_closed: false,
            lock_showing: false,
            lock: None,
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
            consents: Vec::new(),
            consent_cancels: Vec::new(),
            launches: Vec::new(),
            last_launch: 0,
            bridge: None,
            bus_socket: None,
            #[cfg(debug_assertions)]
            unasked: false,
        }
    }
}

pub(crate) type SharedHub = Arc<Mutex<A11yHub>>;

impl A11yHub {
    pub(crate) fn new(shell_client: u64) -> Self {
        Self {
            shell_client,
            ..Self::default()
        }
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

    pub(crate) fn register_client(&mut self, client: u64, trusted: bool, person_only: bool) {
        self.clients.insert(
            client,
            ClientRecord {
                trusted,
                person_only,
                ..ClientRecord::default()
            },
        );
    }

    /// Where `surface`'s window geometry starts (its shadow's size).
    pub(crate) fn set_window_origin(&mut self, client: u64, surface: u32, origin: (i32, i32)) {
        let Some(record) = self.clients.get_mut(&client) else {
            return;
        };
        if origin == (0, 0) {
            record.origins.remove(&surface);
        } else if record.origins.len() < MAX_SURFACE_TITLES || record.origins.contains_key(&surface)
        {
            record.origins.insert(surface, origin);
        }
        if let Some(bridge) = &self.bridge {
            self.wake.insert(bridge.client);
        }
    }

    pub(crate) fn set_client_pid(&mut self, client: u64, pid: u32) {
        if let Some(record) = self.clients.get_mut(&client) {
            record.pid = pid;
        }
    }

    /// Wakes every thread that lists windows: consumers and the bridge.
    fn wake_watchers(&mut self) {
        self.wake.extend(self.consumers.keys().copied());
        if let Some(bridge) = &self.bridge {
            self.wake.insert(bridge.client);
        }
    }

    #[cfg(test)]
    pub(crate) fn grant_for_test(&mut self, client: u64, grant: Grant) {
        if let Some(consumer) = self.consumers.get_mut(&client) {
            consumer.grant = grant;
            consumer.access_asked = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn consumers_for_test(&self) -> Vec<u64> {
        self.consumers.keys().copied().collect()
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
                grant: Grant::None,
                access_asked: false,
                session: 0,
                requester: String::new(),
                transport: None,
                highlight: None,
                curtain: false,
                capture_keys: false,
            },
        );
        id
    }

    /// Marks an agent connection as the one of AI connection `session`.
    pub(crate) fn set_session(
        &mut self,
        client: u64,
        session: u32,
        requester: String,
        transport: (OwnedFd, OwnedFd),
    ) {
        if let Some(consumer) = self.consumers.get_mut(&client) {
            consumer.session = session;
            consumer.requester = requester;
            consumer.transport = Some(transport);
        }
    }

    /// The AI client's pipes, once: sent as `transport` right after hello.
    pub(crate) fn take_transport(&mut self, client: u64) -> Option<(OwnedFd, OwnedFd)> {
        self.consumers
            .get_mut(&client)
            .filter(|consumer| consumer.hello)
            .and_then(|consumer| consumer.transport.take())
    }

    /// `request_access`: queues the prompt for the shell, or answers
    /// [`Grant::None`] at once when the AI connection is off. `Err` is the
    /// protocol error to send.
    pub(crate) fn consumer_request_access(
        &mut self,
        client: u64,
        control: bool,
    ) -> Result<(), u32> {
        let enabled = self.policy.assistant.enabled;
        let allow_control = self.policy.assistant.act;
        let Some(consumer) = self.consumers.get_mut(&client) else {
            return Ok(());
        };
        if consumer.kind != ConsumerKind::Agent {
            return Err(CONSUMER_ERROR_NOT_AGENT);
        }
        if consumer.access_asked {
            return Err(CONSUMER_ERROR_ACCESS_REQUESTED);
        }
        consumer.access_asked = true;
        if !enabled || self.consents.len() >= MAX_CONSENTS {
            self.queue(client, ConsumerEvent::Access(Grant::None.wire()));
            return Ok(());
        }
        let control = control && allow_control;
        #[cfg(debug_assertions)]
        if self.unasked {
            let grant = if control { Grant::Control } else { Grant::Read };
            consumer.grant = grant;
            self.queue(client, ConsumerEvent::Access(grant.wire()));
            self.refresh_reading();
            return Ok(());
        }
        self.consents.push(Consent {
            session: consumer.session,
            client,
            control,
            requester: consumer.requester.clone(),
            sent: false,
        });
        self.wake.insert(self.shell_client);
        Ok(())
    }

    /// The shell's prompts to open and to close, each once.
    pub(crate) fn take_consent_events(&mut self) -> (Vec<(u32, String, bool)>, Vec<u32>) {
        let open = self
            .consents
            .iter_mut()
            .filter(|consent| !consent.sent)
            .map(|consent| {
                consent.sent = true;
                (consent.session, consent.requester.clone(), consent.control)
            })
            .collect();
        (open, std::mem::take(&mut self.consent_cancels))
    }

    /// The person answered the prompt for `session` (from the shell only).
    /// The grant never exceeds what was asked for and what Settings allow.
    pub(crate) fn answer_consent(&mut self, session: u32, grant: u32) {
        let Some(index) = self
            .consents
            .iter()
            .position(|consent| consent.session == session && consent.sent)
        else {
            return;
        };
        let consent = self.consents.remove(index);
        let mut grant = Grant::from_wire(grant);
        if grant == Grant::Control && !consent.control {
            grant = Grant::Read;
        }
        if !self.policy.assistant.enabled {
            grant = Grant::None;
        }
        if let Some(consumer) = self.consumers.get_mut(&consent.client) {
            consumer.grant = grant;
            self.queue(consent.client, ConsumerEvent::Access(grant.wire()));
        }
        self.refresh_reading();
    }

    /// Whether the agent `client` may control apps (`activate_window`,
    /// `launch`): the person allowed control and Settings still do. The
    /// screen reader always may.
    fn may_control(&self, client: u64) -> bool {
        self.consumers.get(&client).is_some_and(|consumer| {
            consumer.kind == ConsumerKind::ScreenReader
                || (consumer.grant == Grant::Control
                    && self.policy.assistant.enabled
                    && self.policy.assistant.act)
        })
    }

    /// `switch_workspace`: whether the agent `client` may switch workspaces
    /// now (control grant and unlocked), else the outcome to answer.
    pub(crate) fn consumer_workspace_control(
        &mut self,
        client: u64,
        now: Instant,
    ) -> Result<(), u32> {
        let Some(kind) = self.live_consumer(client) else {
            return Err(OUTCOME_UNKNOWN);
        };
        self.note_reading(kind, now);
        self.refresh_reading();
        if self.gate_closed || !self.may_control(client) {
            return Err(OUTCOME_DENIED);
        }
        Ok(())
    }

    /// `activate_window` / `manage_window`: the application window's key
    /// when the consumer may see it and control apps, else the outcome to
    /// answer.
    pub(crate) fn consumer_activate(
        &mut self,
        client: u64,
        window: WindowId,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
    ) -> Result<(u64, u32), u32> {
        self.consumer_target(client, window, surfaces, now, false)
    }

    /// The window of synthetic input (keys, text, pointer, scroll, either
    /// end of a drag): as [`Self::consumer_activate`], plus the desktop and
    /// open popups.
    pub(crate) fn consumer_input_target(
        &mut self,
        client: u64,
        window: WindowId,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
    ) -> Result<(u64, u32), u32> {
        self.consumer_target(client, window, surfaces, now, true)
    }

    fn consumer_target(
        &mut self,
        client: u64,
        window: WindowId,
        surfaces: &[SurfaceSnapshot],
        now: Instant,
        desktop_or_popup: bool,
    ) -> Result<(u64, u32), u32> {
        let Some(kind) = self.live_consumer(client) else {
            return Err(OUTCOME_UNKNOWN);
        };
        self.note_reading(kind, now);
        self.refresh_reading();
        let visible = self
            .surface(window, surfaces)
            .filter(|&(key, surface)| {
                (surface.kind == SurfaceKind::Application
                    || (desktop_or_popup
                        && matches!(surface.kind, SurfaceKind::Desktop | SurfaceKind::Popup)))
                    && self
                        .check(client, key, window, surface, surfaces, false)
                        .is_ok()
            })
            .map(|(key, _)| key);
        let Some(key) = visible else {
            return Err(OUTCOME_UNKNOWN);
        };
        if !self.may_control(client) {
            return Err(OUTCOME_DENIED);
        }
        Ok(key)
    }

    /// `launch`: queued for the shell, which answers with the outcome.
    pub(crate) fn consumer_launch(&mut self, client: u64, serial: u32, app: &str, now: Instant) {
        let Some(kind) = self.live_consumer(client) else {
            return;
        };
        self.note_reading(kind, now);
        let outcome = if !self.may_control(client) || self.gate_closed {
            Some(OUTCOME_DENIED)
        } else if self.launches.len() >= MAX_LAUNCHES {
            Some(OUTCOME_BUSY)
        } else {
            None
        };
        if let Some(outcome) = outcome {
            self.queue(client, ConsumerEvent::Result { serial, outcome });
            self.refresh_reading();
            return;
        }
        self.last_launch = self.last_launch.wrapping_add(1).max(1);
        self.launches.push(Launch {
            shell_serial: self.last_launch,
            client,
            serial,
            app: clean_text(app),
            sent: false,
        });
        self.wake.insert(self.shell_client);
        self.refresh_reading();
    }

    /// Launches for the shell to start, each once.
    pub(crate) fn take_launches(&mut self) -> Vec<(u32, String)> {
        self.launches
            .iter_mut()
            .filter(|launch| !launch.sent)
            .map(|launch| {
                launch.sent = true;
                (launch.shell_serial, launch.app.clone())
            })
            .collect()
    }

    /// The shell answered a launch.
    pub(crate) fn launch_answered(&mut self, shell_serial: u32, launched: bool) {
        let Some(index) = self
            .launches
            .iter()
            .position(|launch| launch.shell_serial == shell_serial && launch.sent)
        else {
            return;
        };
        let launch = self.launches.remove(index);
        let outcome = if launched {
            OUTCOME_OK
        } else {
            OUTCOME_UNKNOWN
        };
        self.queue(
            launch.client,
            ConsumerEvent::Result {
                serial: launch.serial,
                outcome,
            },
        );
    }

    /// Disconnects one consumer at once (its AI connection session ended).
    pub(crate) fn close_consumer(&mut self, client: u64) {
        if self.consumers.contains_key(&client) {
            self.remove_consumer(client);
            self.wake.insert(client);
            self.refresh_reading();
        }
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
                consumer.push_event(ConsumerEvent::Command(command));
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
            let mut blocked: HashMap<WindowId, Option<u32>> = HashMap::new();
            for (&window, &key) in &self.window_keys {
                let surface = surfaces.iter().find(|s| (s.client_id, s.surface_id) == key);
                let denial = match surface {
                    None => Some(None),
                    Some(surface) => match self.check(id, key, window, surface, surfaces, true) {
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
        self.wake_watchers();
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
                    consumer
                        .events
                        .retain(|event| !matches!(event, ConsumerEvent::Key { .. }));
                    if std::mem::take(&mut consumer.capture_keys) {
                        consumer.push_event(ConsumerEvent::KeysEnded);
                    }
                }
            }
            let keys: Vec<(u64, u32)> = self.pending.keys().copied().collect();
            for key in keys {
                self.cancel(key, OUTCOME_DENIED);
            }
        }
        self.wake_watchers();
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

    /// The screen reader's `highlight`: `None` (window 0) removes it. A
    /// window the reader cannot see is ignored.
    pub(crate) fn reader_highlight(
        &mut self,
        client: u64,
        highlight: Option<(WindowId, (i32, i32, u32, u32))>,
    ) {
        let known = highlight.is_none_or(|(window, _)| {
            self.window_keys.contains_key(&window) || Some(window) == self.lock_window()
        });
        if let Some(consumer) = self.consumers.get_mut(&client)
            && consumer.kind == ConsumerKind::ScreenReader
            && known
        {
            consumer.highlight = highlight;
        }
    }

    /// The screen reader's `curtain`.
    pub(crate) fn reader_curtain(&mut self, client: u64, on: bool) {
        if let Some(consumer) = self.consumers.get_mut(&client)
            && consumer.kind == ConsumerKind::ScreenReader
        {
            consumer.curtain = on;
        }
    }

    /// The screen reader's `capture_keys`. Refused behind the lock: the
    /// reader is told `keys_ended` at once.
    pub(crate) fn reader_capture_keys(&mut self, client: u64, on: bool) {
        let open = !self.gate_closed && self.policy.screen_reader;
        let Some(consumer) = self
            .consumers
            .get_mut(&client)
            .filter(|consumer| consumer.kind == ConsumerKind::ScreenReader)
        else {
            return;
        };
        consumer.capture_keys = on && open;
        if on && !open {
            consumer.push_event(ConsumerEvent::KeysEnded);
            self.wake.insert(client);
        }
    }

    /// A listening screen reader took the keyboard (`capture_keys`).
    pub(crate) fn reader_capturing(&self) -> bool {
        !self.gate_closed
            && self.policy.screen_reader
            && self.consumers.values().any(|consumer| {
                consumer.kind == ConsumerKind::ScreenReader
                    && consumer.hello
                    && consumer.capture_keys
            })
    }

    /// A captured key for every reader that took the keyboard, at most
    /// [`MAX_QUEUED_KEYS`] queued each.
    pub(crate) fn reader_key(&mut self, key: u32, pressed: bool) {
        if !self.reader_capturing() {
            return;
        }
        for (&id, consumer) in &mut self.consumers {
            if consumer.kind != ConsumerKind::ScreenReader || !consumer.capture_keys {
                continue;
            }
            let queued = consumer
                .events
                .iter()
                .filter(|event| matches!(event, ConsumerEvent::Key { .. }))
                .count();
            if queued < MAX_QUEUED_KEYS {
                consumer
                    .events
                    .push_back(ConsumerEvent::Key { key, pressed });
                self.wake.insert(id);
            }
        }
    }

    /// A finger explores: `target` is the window under it as
    /// `(client, surface)` with surface-local logical coordinates, or
    /// `None` for no window. On the lock screen the lock window is under
    /// every finger, at output coordinates `output`. Only the latest point
    /// waits for each reader.
    pub(crate) fn reader_explore(
        &mut self,
        target: Option<((u64, u32), i32, i32)>,
        output: (i32, i32),
    ) {
        if !self.reader_listening() {
            return;
        }
        let (window, x, y) = if self.lock_served() {
            let Some(window) = self.lock_window() else {
                return;
            };
            (window, output.0, output.1)
        } else {
            target
                .and_then(|(key, x, y)| Some((*self.windows.get(&key)?, x, y)))
                .unwrap_or((0, 0, 0))
        };
        for (&id, consumer) in &mut self.consumers {
            if consumer.kind != ConsumerKind::ScreenReader || !consumer.hello {
                continue;
            }
            consumer
                .events
                .retain(|queued| !matches!(queued, ConsumerEvent::Explore { .. }));
            consumer
                .events
                .push_back(ConsumerEvent::Explore { window, x, y });
            self.wake.insert(id);
        }
    }

    /// What the screen readers show over everything. The highlight follows
    /// its window and goes when the window is not shown to the reader; all
    /// of it goes when the screen reader is off, so a curtain never
    /// outlives the voice.
    pub fn reader_overlay(&self, surfaces: &[SurfaceSnapshot], workspace: u8) -> ReaderOverlay {
        let mut overlay = ReaderOverlay::default();
        if !self.policy.screen_reader {
            return overlay;
        }
        for consumer in self
            .consumers
            .values()
            .filter(|consumer| consumer.kind == ConsumerKind::ScreenReader && consumer.hello)
        {
            overlay.curtain |= consumer.curtain;
            let Some((window, (x, y, width, height))) = consumer.highlight else {
                continue;
            };
            if overlay.highlight.is_some() {
                continue;
            }
            if self.lock_served() {
                if Some(window) == self.lock_window() {
                    overlay.highlight = Some((x, y, width, height));
                }
                continue;
            }
            if self.gate_closed {
                continue;
            }
            let Some(&(client, surface_id)) = self.window_keys.get(&window) else {
                continue;
            };
            if let Some(surface) = surfaces.iter().find(|surface| {
                surface.client_id == client
                    && surface.surface_id == surface_id
                    && !surface.minimized
                    && (surface.kind != SurfaceKind::Application || surface.workspace == workspace)
            }) {
                overlay.highlight = Some((
                    surface.x.saturating_add(x),
                    surface.y.saturating_add(y),
                    width,
                    height,
                ));
            }
        }
        overlay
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
    /// `crystal_shell_v1.set_title` from a trusted client: how its shell
    /// surface is listed. Ignored past [`MAX_SURFACE_TITLES`] per client.
    pub(crate) fn name_surface(&mut self, client: u64, surface: u32, title: &str) {
        let Some(record) = self.clients.get_mut(&client).filter(|r| r.trusted) else {
            return;
        };
        if record.surface_titles.len() >= MAX_SURFACE_TITLES
            && !record.surface_titles.contains_key(&surface)
        {
            return;
        }
        record.surface_titles.insert(surface, clean_text(title));
        self.wake_watchers();
    }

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
        self.wake_watchers();
    }

    /// A window left the surface list. `alive`: the `wl_surface` still
    /// exists, so the app can be told to stop reporting it.
    pub(crate) fn window_gone(&mut self, client: u64, surface: u32, alive: bool) {
        if let Some(record) = self.clients.get_mut(&client) {
            if !alive {
                record.sent.remove(&surface);
                record.events.retain(|event| event.surface() != surface);
                record.private_surfaces.remove(&surface);
                record.surface_titles.remove(&surface);
                record.origins.remove(&surface);
            }
            record.changes.remove(&surface);
            if record.subscribed.remove(&surface).is_some() {
                self.wake_answerer(client);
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
        if self.bridge.as_ref().is_some_and(|b| b.client == client) {
            self.bridge_gone();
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
            self.wake_watchers();
        }
    }

    /// The app destroyed its provider: requests to it are answered unknown.
    pub(crate) fn provider_destroyed(&mut self, client: u64) {
        if let Some(record) = self.clients.get_mut(&client) {
            record.provider = false;
            record.sent.clear();
            record.events.clear();
            self.wake_watchers();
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
            self.wake_watchers();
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
    /// Effective app_id of `surface`: popups carry no xdg_toplevel app_id
    /// of their own, so they inherit from their client's application window
    /// (or `crystal.shell` for trusted peers).
    fn effective_app_id<'a>(
        &self,
        key: (u64, u32),
        surface: &'a SurfaceSnapshot,
        surfaces: &'a [SurfaceSnapshot],
    ) -> &'a str {
        if !surface.app_id.is_empty() {
            return &surface.app_id;
        }
        if surface.kind == SurfaceKind::Popup
            && let Some(parent) = surfaces
                .iter()
                .find(|s| s.client_id == key.0 && !s.app_id.is_empty())
        {
            return &parent.app_id;
        }
        if self.clients.get(&key.0).is_some_and(|r| r.trusted) {
            return SHELL_APP_ID;
        }
        ""
    }

    /// Whether `surface` is private (directly, or as a popup of a private
    /// surface on the same client).
    fn is_private_surface(
        &self,
        key: (u64, u32),
        window: WindowId,
        surface: &SurfaceSnapshot,
    ) -> bool {
        let record = self.clients.get(&key.0);
        if self.private_windows.contains(&window)
            || record.is_some_and(|r| r.private_surfaces.contains(&key.1))
        {
            return true;
        }
        if surface.kind != SurfaceKind::Popup {
            return false;
        }
        if let Some(anchor) = surface.anchor {
            if record.is_some_and(|r| r.private_surfaces.contains(&anchor.root)) {
                return true;
            }
            if let Some(&parent_window) = self.windows.get(&(key.0, anchor.root))
                && self.private_windows.contains(&parent_window)
            {
                return true;
            }
        }
        false
    }

    fn check(
        &self,
        consumer: u64,
        key: (u64, u32),
        window: WindowId,
        surface: &SurfaceSnapshot,
        surfaces: &[SurfaceSnapshot],
        act: bool,
    ) -> Result<(), Denial> {
        let Some((kind, grant)) = self
            .consumers
            .get(&consumer)
            .map(|consumer| (consumer.kind, consumer.grant))
        else {
            return Err(Denial::Window(REASON_DISABLED));
        };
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
                // Nothing at all until the person allows this session.
                if grant == Grant::None {
                    return Err(Denial::Window(REASON_CONSENT));
                }
                // Everything else is open to a session the person allowed,
                // the shell included, except what only the person may
                // answer: prompts that grant access (the shell marks its
                // dialogs private) and the capture prompts.
                if flag(|r| r.person_only) {
                    return Err(Denial::Window(REASON_PRIVATE));
                }
                if self.is_private_surface(key, window, surface) {
                    return Err(Denial::Window(REASON_PRIVATE));
                }
                if !assistant.app_allowed(self.effective_app_id(key, surface, surfaces)) {
                    return Err(Denial::Window(REASON_POLICY));
                }
                if act && (!assistant.act || grant != Grant::Control) {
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
            match self.check(client, key, id, surface, surfaces, false) {
                Err(Denial::Window(reason)) => {
                    blocked.insert(id, reason);
                }
                _ => {
                    let is_focused = focus == Some(key);
                    if is_focused {
                        focused = id;
                    }
                    let record = self.clients.get(&key.0);
                    let trusted = record.is_some_and(|r| r.trusted);
                    // Shell surfaces carry no xdg title or app id: they are
                    // named by the shell itself. Popups have no xdg title
                    // either and inherit their client's app_id.
                    let title = match record.and_then(|r| r.surface_titles.get(&key.1)) {
                        Some(name) if surface.title.is_empty() => name.clone(),
                        _ if surface.kind == SurfaceKind::Popup && surface.title.is_empty() => {
                            "Popup".to_owned()
                        }
                        _ => clean_text(&surface.title),
                    };
                    let app_id = clean_text(self.effective_app_id(key, surface, surfaces));
                    views.push(WindowView {
                        id,
                        app_id,
                        title,
                        trusted,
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
        let visible = self.surface(window, surfaces).filter(|&(key, surface)| {
            self.check(client, key, window, surface, surfaces, false)
                .is_ok()
        });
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
            self.wake_answerer(key.0);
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
        if self
            .check(client, key, window, surface, surfaces, false)
            .is_err()
        {
            return reply(self, OUTCOME_UNKNOWN);
        }
        if perform.is_some()
            && self
                .check(client, key, window, surface, surfaces, true)
                .is_err()
        {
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
        // An app with no provider of its own is described by the AT-SPI
        // bridge, if it runs; otherwise there is nothing to read.
        let answerer = match self.clients.get(&key.0) {
            Some(record) if record.provider => key.0,
            Some(record) if !record.trusted && !record.person_only => match &self.bridge {
                Some(bridge) => bridge.client,
                None => return reply(self, OUTCOME_NO_TREE),
            },
            Some(_) => return reply(self, OUTCOME_NO_TREE),
            None => return reply(self, OUTCOME_UNKNOWN),
        };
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
        let provider_serial = self.next_serial(answerer);
        let op = if perform.is_some() {
            Op::Perform
        } else {
            Op::Snapshot
        };
        self.pending.insert(
            (answerer, provider_serial),
            Pending {
                consumer: client,
                kind,
                consumer_serial: serial,
                provider: key.0,
                answerer,
                surface: key.1,
                window,
                op,
                deadline: now + self.timeout,
            },
        );
        if answerer != key.0 {
            let event = match perform {
                None => BridgeEvent::SnapshotRequest {
                    serial: provider_serial,
                    window,
                },
                Some(request) => BridgeEvent::Perform {
                    serial: provider_serial,
                    window,
                    node: request.node,
                    generation: request.generation,
                    action: request.action.to_wire(),
                    value: request.value,
                },
            };
            if let Some(bridge) = &mut self.bridge {
                bridge.events.push_back(event);
            }
            self.wake.insert(answerer);
            return self.refresh_reading();
        }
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

    fn next_serial(&mut self, answerer: u64) -> u32 {
        let (last, expired) = match &mut self.bridge {
            Some(bridge) if bridge.client == answerer => (&mut bridge.last_serial, &bridge.expired),
            _ => match self.clients.get_mut(&answerer) {
                Some(record) => (&mut record.last_serial, &record.expired),
                None => return 1,
            },
        };
        loop {
            *last = last.wrapping_add(1);
            let serial = *last;
            if serial != 0
                && !self.pending.contains_key(&(answerer, serial))
                && !expired.contains(&serial)
            {
                return serial;
            }
        }
    }

    /// The serials `answerer` (an app or the bridge) may still answer late.
    fn expired_serials(&mut self, answerer: u64) -> Option<&mut VecDeque<u32>> {
        match &mut self.bridge {
            Some(bridge) if bridge.client == answerer => Some(&mut bridge.expired),
            _ => self.clients.get_mut(&answerer).map(|r| &mut r.expired),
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
        if let Some(expired) = self.expired_serials(provider)
            && let Some(index) = expired.iter().position(|&s| s == serial)
        {
            expired.remove(index);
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
            pending.consumer,
            key,
            pending.window,
            surface,
            surfaces,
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
            self.wake_watchers();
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
                consumer.push_event(ConsumerEvent::Changed(window));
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
        match &mut self.bridge {
            Some(bridge) if bridge.client == key.0 => {
                bridge.events.retain(|event| event.serial() != key.1);
                if bridge.expired.len() == MAX_EXPIRED {
                    bridge.expired.pop_front();
                }
                bridge.expired.push_back(key.1);
            }
            _ => {
                if let Some(record) = self.clients.get_mut(&key.0) {
                    record.events.retain(|event| event.serial() != key.1);
                    record.expire(key.1);
                }
            }
        }
        self.queue(
            pending.consumer,
            ConsumerEvent::Result {
                serial: pending.consumer_serial,
                outcome,
            },
        );
    }

    /// Answers a consumer request the broker does not forward to an app.
    pub(crate) fn consumer_result(&mut self, client: u64, serial: u32, outcome: u32) {
        self.queue(client, ConsumerEvent::Result { serial, outcome });
    }

    fn queue(&mut self, client: u64, event: ConsumerEvent) {
        if let Some(consumer) = self.consumers.get_mut(&client) {
            consumer.push_event(event);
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
            self.wake_answerer(owner);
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
        let shell = self.shell_client;
        let cancels = &mut self.consent_cancels;
        self.consents.retain(|consent| {
            if consent.client != client {
                return true;
            }
            if consent.sent {
                cancels.push(consent.session);
            }
            false
        });
        if !self.consent_cancels.is_empty() {
            self.wake.insert(shell);
        }
        self.launches.retain(|launch| launch.client != client);
        self.consumers.remove(&client);
    }

    /// Wakes whoever answers for `owner`'s windows: the app itself, or the
    /// bridge for an app with no provider.
    fn wake_answerer(&mut self, owner: u64) {
        self.wake.insert(owner);
        if let Some(bridge) = &self.bridge
            && self.clients.get(&owner).is_some_and(|r| !r.provider)
        {
            self.wake.insert(bridge.client);
        }
    }

    /// The compositor connected `crystal-atspi` as `client`. A second
    /// bridge replaces the first.
    pub(crate) fn bridge_attached(&mut self, client: u64) {
        self.bridge_gone();
        self.bridge = Some(Bridge {
            client,
            events: VecDeque::new(),
            last_serial: 0,
            expired: VecDeque::new(),
            sent: HashSet::new(),
        });
        self.wake.insert(client);
    }

    /// The private AT-SPI bus's listening socket.
    pub(crate) fn set_bus_socket(&mut self, socket: OwnedFd) {
        self.bus_socket = Some(socket);
    }

    /// A copy of the bus socket for the bridge (`None` without one).
    pub(crate) fn bridge_bus_socket(&self) -> Option<OwnedFd> {
        self.bus_socket.as_ref()?.try_clone().ok()
    }

    /// The bridge destroyed its `crystal_a11y_bridge_v1`.
    pub(crate) fn bridge_detached(&mut self, client: u64) {
        if self.is_bridge(client) {
            self.bridge_gone();
        }
    }

    /// The bridge went away: what waits on it is answered `unknown`.
    fn bridge_gone(&mut self) {
        let Some(client) = self.bridge.as_ref().map(|bridge| bridge.client) else {
            return;
        };
        let keys: Vec<(u64, u32)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.answerer == client)
            .map(|(&key, _)| key)
            .collect();
        for key in keys {
            self.cancel(key, OUTCOME_UNKNOWN);
        }
        self.bridge = None;
        self.refresh_reading();
    }

    pub(crate) fn is_bridge(&self, client: u64) -> bool {
        self.bridge
            .as_ref()
            .is_some_and(|bridge| bridge.client == client)
    }

    /// Whether apps are to expose AT-SPI trees: a consumer is switched on
    /// in Settings (`org.a11y.Status.IsEnabled`).
    pub(crate) fn bridge_enabled(&self) -> bool {
        self.policy.screen_reader || self.policy.assistant.enabled
    }

    /// The windows the bridge describes: those of apps with no provider of
    /// their own, never the trusted peers' or person-only ones. Empty while
    /// no consumer is switched on.
    pub(crate) fn bridge_windows(
        &self,
        surfaces: &[SurfaceSnapshot],
        focus: Option<(u64, u32)>,
    ) -> Vec<BridgeWindow> {
        if !self.bridge_enabled() {
            return Vec::new();
        }
        let by_key: HashMap<(u64, u32), &SurfaceSnapshot> = surfaces
            .iter()
            .map(|surface| ((surface.client_id, surface.surface_id), surface))
            .collect();
        let mut windows: Vec<BridgeWindow> = self
            .windows
            .iter()
            .filter_map(|(&key, &id)| {
                let record = self.clients.get(&key.0)?;
                if record.provider || record.trusted || record.person_only {
                    return None;
                }
                let surface = by_key.get(&key)?;
                let title = if surface.kind == SurfaceKind::Popup && surface.title.is_empty() {
                    "Popup".to_owned()
                } else {
                    clean_text(&surface.title)
                };
                Some(BridgeWindow {
                    id,
                    pid: record.pid,
                    app_id: clean_text(self.effective_app_id(key, surface, surfaces)),
                    title,
                    focused: focus == Some(key),
                    origin: record.origins.get(&key.1).copied().unwrap_or((0, 0)),
                    size: (surface.width, surface.height),
                })
            })
            .collect();
        windows.sort_unstable_by_key(|window| window.id);
        windows
    }

    /// Subscribe changes, then requests, for the bridge.
    pub(crate) fn take_bridge_events(
        &mut self,
        client: u64,
    ) -> (Vec<(WindowId, bool)>, Vec<BridgeEvent>) {
        if !self.is_bridge(client) {
            return (Vec::new(), Vec::new());
        }
        let wanted: HashSet<WindowId> = if self.gate_closed {
            HashSet::new()
        } else {
            self.windows
                .iter()
                .filter(|(key, _)| {
                    self.clients
                        .get(&key.0)
                        .is_some_and(|r| !r.provider && r.subscribed.contains_key(&key.1))
                })
                .map(|(_, &id)| id)
                .collect()
        };
        let window_keys = &self.window_keys;
        let Some(bridge) = self.bridge.as_mut() else {
            return (Vec::new(), Vec::new());
        };
        // A window that is gone was already removed from the bridge's list.
        bridge
            .sent
            .retain(|window| window_keys.contains_key(window));
        let mut changes: Vec<(WindowId, bool)> = bridge
            .sent
            .iter()
            .filter(|window| !wanted.contains(window))
            .map(|&window| (window, false))
            .chain(
                wanted
                    .iter()
                    .filter(|window| !bridge.sent.contains(window))
                    .map(|&window| (window, true)),
            )
            .collect();
        changes.sort_unstable();
        for &(window, on) in &changes {
            if on {
                bridge.sent.insert(window);
            } else {
                bridge.sent.remove(&window);
            }
        }
        (changes, bridge.events.drain(..).collect())
    }

    /// The bridge saw a subscribed window's tree change. The bridge limits
    /// itself to one per [`CHANGE_INTERVAL`]; consumers coalesce.
    pub(crate) fn bridge_changed(&mut self, client: u64, window: WindowId) {
        if self.gate_closed || !self.is_bridge(client) {
            return;
        }
        let Some(&(owner, surface)) = self.window_keys.get(&window) else {
            return;
        };
        if self
            .clients
            .get(&owner)
            .is_some_and(|r| !r.provider && r.subscribed.contains_key(&surface))
        {
            self.forward_change(window);
        }
    }

    /// The bridge has no tree for the window a request named: the consumer
    /// is answered `no_tree`. `false` for a serial never pending.
    pub(crate) fn bridge_no_tree(
        &mut self,
        client: u64,
        serial: u32,
        surfaces: &[SurfaceSnapshot],
    ) -> bool {
        if !self.is_bridge(client) {
            return false;
        }
        let answer = match self.take_answer(client, serial, Op::Snapshot) {
            Answer::Bad => self.take_answer(client, serial, Op::Perform),
            answer => answer,
        };
        match answer {
            Answer::Pending(pending) => {
                if self.recheck(&pending, surfaces) {
                    self.queue(
                        pending.consumer,
                        ConsumerEvent::Result {
                            serial: pending.consumer_serial,
                            outcome: OUTCOME_NO_TREE,
                        },
                    );
                }
                self.refresh_reading();
                true
            }
            Answer::Expired => true,
            Answer::Bad => false,
        }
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
                || (consumer.kind == ConsumerKind::Agent
                    && consumer.hello
                    && consumer.grant != Grant::None
                    && !self.gate_closed)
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
    /// Bridge connections only: the bus socket went out.
    pub(crate) bridge_bus_sent: bool,
    /// Bridge connections only: the last `enabled` sent.
    pub(crate) bridge_enabled_sent: Option<bool>,
    /// Bridge connections only: the windows last listed.
    pub(crate) bridge_windows_sent: HashMap<WindowId, BridgeWindow>,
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
            bridge_bus_sent: false,
            bridge_enabled_sent: None,
            bridge_windows_sent: HashMap::new(),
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
            buffer_transform: crate::desktop::BufferTransform::NORMAL,
            pixel_bounds: None,
            packed: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            jelly: Default::default(),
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

    fn hub_with_window(policy: A11yPolicy) -> (A11yHub, Vec<SurfaceSnapshot>) {
        let mut hub = A11yHub::new(SHELL);
        hub.set_policy(policy, &[]);
        hub.register_client(APP, false, false);
        hub.register_client(SHELL, true, false);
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

    /// A consumer that said hello; an agent the person allowed control.
    fn consumer(hub: &mut A11yHub, kind: ConsumerKind) -> u64 {
        let id = hub.register_consumer(kind);
        if kind == ConsumerKind::Agent {
            hub.grant_for_test(id, Grant::Control);
        }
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

    /// H1: a user-writable install (the test binary lives in the user's
    /// target directory) spawns no consumer, unless the install check is
    /// explicitly off.
    #[test]
    fn consumers_need_a_root_owned_install() {
        if crystal_sys::process::user_id() == 0 {
            return; // root owns the build tree too
        }
        let exe = std::env::current_exe().unwrap();
        assert!(!install_is_trusted(&exe), "test binary is not root-owned");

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

    /// An agent connection of AI connection session 7 that said hello and
    /// has not been allowed anything.
    fn session(hub: &mut A11yHub) -> u64 {
        let id = hub.register_consumer(ConsumerKind::Agent);
        let pipe = || OwnedFd::from(File::open("/dev/null").unwrap());
        hub.set_session(id, 7, "claude".into(), (pipe(), pipe()));
        hub.consumer_hello(id);
        id
    }

    #[test]
    fn an_agent_sees_nothing_until_the_person_allows_its_session() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
        let agent = session(&mut hub);
        assert!(hub.take_transport(agent).is_some());
        assert!(hub.take_transport(agent).is_none(), "the pipes go once");
        // Before the answer: no window, no indicator, every window missing.
        let (views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert!(views.is_empty());
        assert_eq!(hub.reading_kinds_at(now), 0);
        hub.consumer_snapshot(agent, 1, 1, &surfaces, now);
        assert_eq!(results(&mut hub, agent), [(1, OUTCOME_UNKNOWN)]);
        // One prompt per session, shown by the shell alone.
        assert_eq!(hub.consumer_request_access(agent, true), Ok(()));
        assert_eq!(
            hub.consumer_request_access(agent, true),
            Err(CONSUMER_ERROR_ACCESS_REQUESTED)
        );
        let (open, cancels) = hub.take_consent_events();
        assert_eq!(open, [(7, "claude".to_owned(), true)]);
        assert!(cancels.is_empty());
        assert!(hub.take_consent_events().0.is_empty(), "shown once");
        // Answers for other sessions change nothing.
        hub.answer_consent(8, GRANT_CONTROL);
        assert!(hub.take_consumer_events(agent).is_empty());
        hub.answer_consent(7, GRANT_CONTROL);
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Access(GRANT_CONTROL)]
        ));
        let (views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert_eq!(views.iter().map(|v| v.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(hub.reading_kinds_at(now), ConsumerKind::Agent.reading_bit());
        // A second answer to the same prompt is ignored.
        hub.answer_consent(7, GRANT_NONE);
        assert!(hub.take_consumer_events(agent).is_empty());
        // The screen reader never asks.
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        assert_eq!(
            hub.consumer_request_access(reader, false),
            Err(CONSUMER_ERROR_NOT_AGENT)
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    fn dev_allow_agent_grants_without_a_prompt_only_what_was_asked() {
        for (asked, granted) in [(true, GRANT_CONTROL), (false, GRANT_READ)] {
            let (mut hub, _) = hub_with_window(agent_policy(true));
            hub.unasked = true;
            let agent = session(&mut hub);
            hub.consumer_request_access(agent, asked).unwrap();
            assert!(hub.take_consent_events().0.is_empty(), "no prompt");
            assert!(matches!(
                hub.take_consumer_events(agent)[..],
                [ConsumerEvent::Access(grant)] if grant == granted
            ));
            assert_eq!(
                hub.reading_kinds_at(Instant::now()),
                ConsumerKind::Agent.reading_bit()
            );
        }
    }

    #[test]
    fn a_grant_never_exceeds_the_request_or_settings() {
        let now = Instant::now();
        // Settings forbid acting: the prompt asks for reading only, and a
        // control answer counts as read.
        let (mut hub, surfaces) = hub_with_window(agent_policy(false));
        let agent = session(&mut hub);
        hub.consumer_request_access(agent, true).unwrap();
        assert_eq!(
            hub.take_consent_events().0,
            [(7, "claude".to_owned(), false)]
        );
        hub.answer_consent(7, GRANT_CONTROL);
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Access(GRANT_READ)]
        ));
        hub.consumer_perform(
            agent,
            2,
            1,
            perform_request(7, 0, Action::Activate),
            &surfaces,
            now,
        );
        assert_eq!(results(&mut hub, agent), [(2, OUTCOME_DENIED)]);
        assert_eq!(
            hub.consumer_activate(agent, 1, &surfaces, now),
            Err(OUTCOME_DENIED)
        );
        hub.consumer_launch(agent, 3, "Files", now);
        assert_eq!(results(&mut hub, agent), [(3, OUTCOME_DENIED)]);
        assert!(hub.take_launches().is_empty());

        // The AI connection is off: answered at once, no prompt.
        let (mut hub, _) = hub_with_window(A11yPolicy::default());
        let agent = session(&mut hub);
        hub.consumer_request_access(agent, true).unwrap();
        assert!(hub.take_consent_events().0.is_empty());
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Access(GRANT_NONE)]
        ));

        // Declined: still nothing.
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
        let agent = session(&mut hub);
        hub.consumer_request_access(agent, false).unwrap();
        hub.take_consent_events();
        hub.answer_consent(7, GRANT_NONE);
        hub.take_consumer_events(agent);
        assert!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .is_empty()
        );
    }

    #[test]
    fn a_session_that_ends_closes_its_prompt() {
        let (mut hub, _) = hub_with_window(agent_policy(true));
        let agent = session(&mut hub);
        hub.consumer_request_access(agent, true).unwrap();
        // Not shown yet: nothing to close.
        hub.close_consumer(agent);
        assert_eq!(hub.take_consent_events(), (Vec::new(), Vec::new()));

        let agent = session(&mut hub);
        hub.consumer_request_access(agent, true).unwrap();
        assert_eq!(hub.take_consent_events().0.len(), 1);
        hub.close_consumer(agent);
        assert_eq!(hub.take_consent_events(), (Vec::new(), vec![7]));
        // A late answer reaches no one.
        hub.answer_consent(7, GRANT_CONTROL);
        assert!(hub.consumer_closed(agent));
    }

    #[test]
    fn control_activates_windows_and_launches_apps_through_the_shell() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        assert_eq!(
            hub.consumer_activate(agent, 1, &surfaces, now),
            Ok((APP, 3))
        );
        // The shell (window 2) answers like a missing window.
        assert_eq!(
            hub.consumer_activate(agent, 2, &surfaces, now),
            Err(OUTCOME_UNKNOWN)
        );
        hub.consumer_launch(agent, 4, "Files\u{202e}", now);
        let launches = hub.take_launches();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].1, "Files", "launch text is cleaned");
        assert!(hub.take_launches().is_empty(), "sent once");
        hub.launch_answered(launches[0].0, true);
        assert_eq!(results(&mut hub, agent), [(4, OUTCOME_OK)]);
        hub.consumer_launch(agent, 5, "nothing", now);
        let serial = hub.take_launches()[0].0;
        hub.launch_answered(serial, false);
        assert_eq!(results(&mut hub, agent), [(5, OUTCOME_UNKNOWN)]);
        // The screen reader may switch windows without a grant.
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        assert_eq!(
            hub.consumer_activate(reader, 1, &surfaces, now),
            Ok((APP, 3))
        );
    }

    #[test]
    fn input_and_drags_reach_the_desktop_but_activation_does_not() {
        let now = Instant::now();
        let (mut hub, mut surfaces) = hub_with_window(agent_policy(true));
        surfaces[1].kind = SurfaceKind::Desktop;
        // Mapped again as the desktop: a new window id, 3.
        hub.window_mapped(SHELL, 4, SurfaceKind::Desktop);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        assert_eq!(
            hub.consumer_input_target(agent, 3, &surfaces, now),
            Ok((SHELL, 4))
        );
        assert_eq!(
            hub.consumer_input_target(agent, 1, &surfaces, now),
            Ok((APP, 3))
        );
        assert_eq!(
            hub.consumer_activate(agent, 3, &surfaces, now),
            Err(OUTCOME_UNKNOWN)
        );
        // Without act, no input anywhere.
        let (mut hub, mut surfaces) = hub_with_window(agent_policy(false));
        surfaces[1].kind = SurfaceKind::Desktop;
        hub.window_mapped(SHELL, 4, SurfaceKind::Desktop);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        assert_eq!(
            hub.consumer_input_target(agent, 3, &surfaces, now),
            Err(OUTCOME_DENIED)
        );
    }

    #[test]
    fn agent_policy_matrix() {
        let now = Instant::now();
        // Disabled assistant: nothing visible, every window unknown.
        let (mut hub, surfaces) = hub_with_window(A11yPolicy::default());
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

        // Enabled: every window is readable, the shell's included.
        let (mut hub, surfaces) = hub_with_window(agent_policy(false));
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let (views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert_eq!(views.iter().map(|v| v.id).collect::<Vec<_>>(), [1, 2]);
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

        // deny_apps hides an app, whatever the case of its id.
        let mut policy = agent_policy(true);
        policy.assistant.deny_apps = vec!["CRYSTAL.ONYX".into()];
        let (mut hub, surfaces) = hub_with_window(policy);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let (views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert_eq!(views.iter().map(|v| v.id).collect::<Vec<_>>(), [2]);
        hub.consumer_subscribe(agent, 1, true, &surfaces, now);
        assert!(matches!(
            hub.take_consumer_events(agent)[..],
            [ConsumerEvent::Removed(1)]
        ));

        // A client the person alone may answer (the capture prompt) is never
        // the agent's; the screen reader still reads it.
        let (mut hub, mut surfaces) = hub_with_window(agent_policy(true));
        hub.register_client(11, false, true);
        hub.window_mapped(11, 1, SurfaceKind::Application);
        surfaces.push(surface(11, 1, "crystal.capture"));
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        let (views, _) = hub.consumer_windows(agent, &surfaces, None).unwrap();
        assert_eq!(views.iter().map(|v| v.id).collect::<Vec<_>>(), [1, 2]);
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        assert_eq!(
            hub.consumer_windows(reader, &surfaces, None)
                .unwrap()
                .0
                .len(),
            3
        );
    }

    /// L3: hidden and nonexistent windows answer the same.
    #[test]
    fn hidden_windows_are_indistinguishable_from_missing_ones() {
        let now = Instant::now();
        let mut policy = agent_policy(true);
        policy.assistant.deny_apps = vec!["crystal.onyx".into()];
        let (mut hub, surfaces) = hub_with_window(policy);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        for window in [1, 999] {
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
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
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
        // M4: the agent may move focus, and learns that a secret field has
        // it, but never what it holds.
        let secret = delivered.nodes.iter().find(|n| n.id == 3).unwrap();
        assert!(secret.states.contains(StateFlags::FOCUSED));
        assert!(secret.actions.contains(ActionFlags::FOCUS));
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
        // Not offered and unknown nodes are denied.
        assert_eq!(
            perform(&mut hub, 4, 2, 1, Action::LongPress),
            [(4, OUTCOME_DENIED)]
        );
        assert_eq!(
            perform(&mut hub, 5, 9, 1, Action::Activate),
            [(5, OUTCOME_DENIED)]
        );
        // Focus goes through, and so do a secret node's offered actions:
        // acting on a field never reads it.
        assert!(perform(&mut hub, 6, 3, 1, Action::Activate).is_empty());
        assert!(perform(&mut hub, 7, 2, 1, Action::Focus).is_empty());
        assert_eq!(hub.take_provider_events(APP).1.len(), 2);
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
        let (mut hub, surfaces) = hub_with_window(reader_policy());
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
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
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
        let (mut hub, _) = hub_with_window(agent_policy(true));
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
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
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
        let (mut hub, surfaces) = hub_with_window(reader_policy());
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
            let (mut hub, surfaces) = hub_with_window(agent_policy(true));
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
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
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
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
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
        let (mut hub, mut surfaces) = hub_with_window(reader_policy());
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
            hub.register_client(client, false, false);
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
        // L4: each app counts its own serials independently.
        let (_, other_events) = hub.take_provider_events(100);
        assert_eq!(
            other_events.first(),
            Some(&ProviderEvent::SnapshotRequest {
                serial: 1,
                surface: 1
            })
        );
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

    /// M6: forwarded changes are rate-limited per window, with a trailing
    /// deadline only while one is held.
    #[test]
    fn changes_are_rate_limited_per_window() {
        let now = Instant::now();
        let (mut hub, surfaces) = hub_with_window(reader_policy());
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
        let (mut hub, surfaces) = hub_with_window(agent_policy(true));
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        let agent = consumer(&mut hub, ConsumerKind::Agent);
        assert_eq!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .len(),
            2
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
        assert_eq!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .iter()
                .map(|v| v.id)
                .collect::<Vec<_>>(),
            [2]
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
        assert_eq!(
            hub.consumer_windows(agent, &surfaces, None)
                .unwrap()
                .0
                .iter()
                .map(|v| v.id)
                .collect::<Vec<_>>(),
            [2]
        );

        // Declared private by the app before its first commit.
        let (mut hub, mut surfaces) = hub_with_window(agent_policy(true));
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
        assert_eq!(ids, [1, 2]);
    }

    #[test]
    fn consumer_event_queue_is_capped_and_sheds_changes_first() {
        let (mut hub, _surfaces) = hub_with_window(A11yPolicy {
            screen_reader: true,
            ..A11yPolicy::default()
        });
        let reader = consumer(&mut hub, ConsumerKind::ScreenReader);
        // Push a mix of Changed and Result events past MAX_CONSUMER_EVENTS.
        for i in 0..MAX_CONSUMER_EVENTS as u64 {
            let consumer_entry = hub.consumers.get_mut(&reader).expect("consumer exists");
            consumer_entry.queued_changes.insert(i);
            consumer_entry.push_event(ConsumerEvent::Changed(i));
        }
        assert_eq!(hub.consumers[&reader].events.len(), MAX_CONSUMER_EVENTS);

        // Adding a Result evicts the oldest Changed and clears its queued_changes entry.
        hub.consumer_result(reader, 99, OUTCOME_OK);
        let entry = &hub.consumers[&reader];
        assert_eq!(entry.events.len(), MAX_CONSUMER_EVENTS);
        assert!(
            !entry.queued_changes.contains(&0),
            "evicted Changed window must be removed from queued_changes"
        );
        assert!(matches!(
            entry.events.back(),
            Some(ConsumerEvent::Result {
                serial: 99,
                outcome: OUTCOME_OK
            })
        ));

        // Even flooding non-Changed events stays strictly within MAX_CONSUMER_EVENTS.
        for serial in 100..(100 + MAX_CONSUMER_EVENTS as u32 + 50) {
            hub.consumer_result(reader, serial, OUTCOME_OK);
        }
        assert_eq!(hub.consumers[&reader].events.len(), MAX_CONSUMER_EVENTS);
    }
}
