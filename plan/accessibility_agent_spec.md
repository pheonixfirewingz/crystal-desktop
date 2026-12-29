# Accessibility and Agent Groundwork

Status: groundwork. This spec defines how Crystal exposes the meaning of
every Crystal app's UI to two kinds of trusted consumer, a **screen reader**
and an **AI agent**, without opening a path for other software to read
private data or drive apps.

The screen reader is the first consumer. The agent reuses the same channel
under a stricter policy. The groundwork stage built the framework, the
protocol, the compositor broker, the policy, the configuration, and tests
driven by a test consumer. The screen reader consumer, `crystal-reader`,
followed (see "Screen reader"); the agent has no binary yet.

## Why Crystal can do this

Every Crystal app is `view() -> Node<Msg>` plus `update(Msg)`. The framework
holds every visible element, its state, and the exact `Msg` each control
emits. The semantic tree is the UI the app draws, not a second copy, so it
cannot drift. Activating a node delivers that node's own `Msg`, which runs the
same code as a real click.

## Energy and memory

- No consumer running means no work. Apps build no semantic snapshot, send no
  messages, and arm no timers. The compositor holds no semantic state.
- Apps describe their trees only while a consumer subscribes to one of their
  surfaces, and only after a frame that changed the tree. Notifications are
  coalesced to at most one per committed frame.
- Snapshots are built on request, written once into a sealed memfd, and
  dropped after they are sent. Nothing is cached per frame.

## Threat model

### Assets

1. What apps show: documents, messages, file names, terminal output.
2. Secrets: password fields, the lock screen, key and token entry.
3. The power to act: any `Msg` an app accepts, which can send, delete,
   change settings, or move data between apps.

### Attackers

| Attacker | Can do | Must not gain |
|---|---|---|
| **A1** Any Wayland client on the public socket | Bind public globals, draw, send any bytes | Any other app's tree, any action in another app, consumer status |
| **A2** A malicious Crystal-framework app | Lie in its own tree, flood, send oversized or malformed snapshots, write text aimed at the agent | Effects beyond its own surfaces, posing as the shell or another app, crashing or stalling the compositor or a consumer |
| **A3** Hostile content inside an honest app (web page, file, message, command output) | Put any text into a tree | Agent actions the user did not approve (prompt injection) |
| **A4** A local process of the same user that is not a Wayland client | Connect to sockets, call D-Bus, read env, edit user config | Consumer status by editing config, env, or by connecting to anything |
| **A5** A consumer with a bug or a compromised model | Send any consumer request | Secret field contents, the lock screen, apps the policy excludes, unconfirmed high-risk actions |

Out of scope: an attacker running as the same user who can already `ptrace`
the compositor or a consumer. Crystal must not add an easier path than
that. In particular, replacing binaries in the install directory must not
be such a path: a secure install is root-owned (I2), and a user-writable
install gets no consumers.

### Invariants

- **I1 No address, no access.** No listening socket, no D-Bus name, no
  filesystem path grants tree access or actions. A consumer holds a
  pre-connected socket the compositor created and passed at spawn (fd 3), the
  same model as `crystal_shell_v1` and `CRYSTAL_SHELL_FD`. The consumer
  global is announced only on such connections, never on the public socket.
- **I2 Consumer binaries are fixed and root-owned.** The compositor spawns
  consumers only from compiled-in names next to its own executable
  (`a11y::consumer_executable`), and only when the binary and every
  directory above it are owned by root and not group- or world-writable
  (`crystal_sys::fs::root_owned_file`). Configuration can turn a consumer
  on or off. It can never name a binary, path, or argument. The only
  override is the compositor flag `--insecure-dev-consumers` (and
  `cfg(test)`), which prints a warning; no environment variable or config
  key lifts the check. Consumers start with an allowlisted environment.
- **I3 Secrets never leave the app.** Redaction happens in the app process,
  in `crystal-ui`, before serialisation. A masked `TextField` or a subtree
  marked `Sensitivity::Secret` is exported as role, label, and length class
  only, never its text, selection, or caret. Actions cannot set or read a
  secret's value. The compositor drops `value` from any secret node it
  receives as a second layer. Changes confined to secret content do not
  move the tree's generation or send `changed`, so their count and timing
  never leave the app either.
- **I4 The compositor owns identity.** Every node a consumer sees carries the
  window's `app_id`, a compositor-assigned window id, and whether the window
  belongs to a trusted peer (shell, desktop). These come from compositor state,
  never from the snapshot. Apps cannot claim to be the shell or another app.
- **I5 Apps answer only the compositor.** Snapshot and action requests reach
  an app only as events on its own Wayland connection. Apps never see another
  app's tree, and no request lets one client name another client's surface.
- **I6 Policy is enforced by the compositor, per request.**
  - Nothing is served while the session is locked, blanked, or on an inactive
    VT, except the lock screen's public controls to the screen reader.
  - The lock screen and any surface marked `Sensitivity::Private` are never
    served to the agent.
  - The agent sees only windows its policy allows. The default policy denies
    everything except Crystal's own apps, and `assistant.enabled = false`
    denies all.
  - Agent actions run only on allowed windows, never on secret nodes, never
    on shell surfaces, and never move keyboard focus in this stage.
  - Windows a consumer may not see answer exactly like windows that do not
    exist.
- **I7 Bounded everything.** The compositor and consumers read snapshots with
  positioned I/O from a sealed memfd and never `mmap` peer memory. Limits:
  1 MiB per snapshot, 8192 nodes, 64 levels deep, 4 KiB per string. Parsing
  is strict and returns errors, never panics. Change notifications are
  coalesced and rate-limited per window. Pending requests are bounded per
  consumer and per consumer and app.
- **I8 Visible when reading.** While any consumer subscribes to, snapshots,
  or acts on a window, for 5 s after its last such request, and for the
  agent whenever it is connected and windows are served, the shell's
  taskbar shows a reading indicator. The compositor sends it as a
  `crystal_shell_v1` event, which no app can see or suppress.
- **I9 Untrusted text stays data.** Every string in a tree is untrusted. The
  agent marks tree text as data in its model input. Actions that move data out
  of the source app (paste into another app, open a URL, write a file,
  anything that touches the network) need a confirmation that the shell
  draws. The agent cannot draw, dismiss, or answer that confirmation.
- **I10 Consumers are reaped and contained.** The compositor supervises each
  consumer as a `SessionChild`, reaps it on exit, and restarts it with
  backoff. A consumer that breaks the protocol is disconnected. Requests
  cancelled for any reason (lock, switch-off, disconnect, unmap, policy
  change, timeout) are taken back from the app's queue, so they never run.
- **I11 No pixels for agents.** Agents and apps read and drive the desktop
  through the tree, never through screen pixels. Pixels leave the
  compositor only through `crystal-capture`: `crystal_capture_v1` is
  advertised and bindable only on connections the compositor made for the
  `crystal-capture` it started itself, as it starts consumers (I1, I2: the
  root-owned install next to the compositor, an allowlisted environment,
  descriptor 3), and on connections those passed in. The peer's executable
  is not enough: any process could start the binary with a preloaded
  library. A `crystal-capture` started any other way can only ask the
  compositor to start one (`crystal_capture_launcher_v1`). The
  shell lost its capture request. Nothing else can capture: no third-party
  capture protocol (`ext_image_copy_capture_v1`, wlr-screencopy), no
  remote-desktop or input-capture portal. The binary asks the user every
  time (each screenshot, recording, screen-sharing stream, and colour
  pick), and answers are never stored.

## Configuration (`crystal-config`)

Two objects in `config.json` (no `schema_version` bump: both are optional):

```jsonc
"accessibility": {
  "screen_reader": false   // spawn the screen reader consumer
},
"assistant": {
  "enabled": false,        // master switch; false means no agent process
  "level": "on_request",   // "on_request" | "ambient"
  "read_windows": true,    // may read allowed windows' trees
  "act": false,            // may perform actions at all
  "allow_apps": [],        // extra app_ids beyond Crystal's own apps
  "deny_apps": []          // always excluded, wins over allow
}
```

Types: `AccessibilitySettings { screen_reader }`,
`AssistantSettings { enabled, level: AssistantLevel, read_windows, act,
allow_apps, deny_apps }`.

- An absent section is the default. A section that is not an object, has
  an unknown key, or has any invalid field falls back whole to the
  default (everything off), never to the fields that parsed. The rest of
  the file still loads. `Config::validate` refuses to save invalid lists.
- `allow_apps` and `deny_apps` hold at most 256 app ids of 1–255 bytes
  with no whitespace or control characters. Duplicates are dropped.
- `AssistantSettings::app_allowed(app_id, crystal_app)` is the window
  policy: off unless `enabled` and `read_windows`; `deny_apps` matches
  case-insensitively and wins; then Crystal's own apps; then `allow_apps`
  by exact match. The compositor adds one rule for the agent: Crystal's
  Settings (`crystal-refract`) and task manager (`crystal-quartz`),
  recognised by their executable, need an exact `allow_apps` entry for
  their app id (`a11y::AGENT_SENSITIVE_EXECUTABLES`). `crystal_app` comes
  from what the compositor knows about
  the client (for example, that it launched a sibling executable), never
  from its `app_id`. An `app_id` is self-reported, so the lists are a
  convenience between honest apps, not a boundary against A2.

`ConfigWatcher` changes apply live. Turning a consumer off disconnects it at
once and drops its subscriptions.

## Framework (`crystal-ui`)

### Semantics on nodes

Each widget reports a default `Role` and label from what it already holds.
For example, `Button.label` becomes a button and `IconButton`'s accessible
label becomes a button. Apps may override with
`Node::semantics(Semantics { .. })`. A control with no text of its own (a
switch, a slider, a custom widget) takes its name from the caption beside it
through `Node::named`: `settings::row` and `stacked_row`, the dialog toggles,
and Quick Settings' brightness and volume sliders do this, so the reader says
"Bluetooth, toggle, on", not "toggle, on".

```rust
pub enum Role { Window, Group, Button, Toggle, Label, Heading, Image, TextField,
    TextArea, Slider, List, ListItem, Grid, Cell, Tab, TabList, Menu, MenuItem,
    Dialog, Alert, ProgressBar, Link, Custom }

pub enum Sensitivity { Public, Private, Secret }

pub struct Semantics {
    pub role: Option<Role>,
    pub label: Option<String>,
    pub description: Option<String>,
    pub sensitivity: Sensitivity,
    pub live: bool,   // announce changes (alerts, progress, status lines)
    pub checked: Option<bool>,  // toggles built from containers
}
```

`Role` is `crystal_wayland::a11y::Role`, which `crystal_ui::a11y`
re-exports. `Semantics` is stored on the node as `Option<Box<Semantics>>`.

- `Secret` applies to its subtree. A masked `TextField` is `Secret`
  automatically. A secret node exports its role, its explicit
  `Semantics::label`, and its flags. Widget text under it (labels, values,
  editor text) is never read. No length is exported.
- `description` is exported as the node's `value` when the node has no
  value of its own. The wire format has no separate field.
- `Private` applies to its subtree. The screen reader may read it. The agent
  may not, and the compositor enforces that.
- `Custom` widgets export role `Custom` with no text unless they implement an
  optional `CustomWidget::describe`.

### Export

`a11y::snapshot(&Tree<Msg>) -> A11ySnapshot` walks the retained tree with
the rects of its last layout. `a11y::encode(&Tree<Msg>) -> Vec<u8>` adds the
wire encoding. Node 0 is a synthetic `Window` (id `a11y::WINDOW_NODE_ID`,
empty label: the compositor supplies identity). Layout containers are
flattened. Purely decorative leaves are left out. A clickable container
becomes a control whose label is its descendants' text. The generation is
`Tree::semantic_revision`, which moves on rebuilds and focus changes, but
not on changes confined to secret content: inside a `Secret` subtree or a
masked editor, only structure (nodes added, removed, or reordered, and
semantics overrides) and focus move it. Text, caret, and repaints there do
not, so typing a password sends no `changed` and keeps the generation.

`a11y::root_private(&Tree)` is true when the root node is `Private`. The
runner then sends `set_private(surface)` once, before the surface's first
commit, so the agent never lists the window.

```rust
pub struct A11yNode {
    pub id: u64,            // WidgetId when the app set one, else a stable
                            // path hash of the node's position in the tree
    pub role: Role,
    pub label: String,
    pub value: Option<String>,   // None for Secret
    pub selection: Option<TextSelection>, // editors: anchor and caret,
                                 // byte offsets into value; None for Secret
    pub rect: Rect,              // surface-local logical px
    pub states: StateFlags,      // disabled, focused, selected, checked,
                                 // expanded, secret, private, live
    pub actions: ActionFlags,    // activate, long_press, set_value, focus,
                                 // scroll
    pub children: Vec<u32>,      // indices into nodes
}
pub struct A11ySnapshot { pub generation: u64, pub truncated: bool,
                         pub nodes: Vec<A11yNode> }
```

The export enforces the I7 limits itself. When a limit is hit it truncates
and sets a `truncated` flag.

Editors (`TextField`, `TextArea`, focused `SearchField`) export their caret
and selection as `TextSelection { anchor, caret }`, byte offsets into the
exported value (equal when nothing is selected). A long text exports a
window of at most `MAX_STRING_BYTES` around the caret
(`editor::caret_window`, starting on a line start when one is near), with
offsets local to that window. Masked and secret editors export neither
value nor selection, and their caret moves do not move the generation.

### Wire codec (`crystal-wayland/src/a11y.rs`)

The snapshot types, `Role`, the flag sets, `Action`, the limits, and a strict
little-endian binary codec live in `crystal-wayland`. Both `crystal-ui` (which
encodes) and `crystal-comp` (which decodes, validates, sanitises, and
re-encodes) depend on that crate, and the compositor does not depend on
`crystal-ui`. Binary, not JSON, keeps the untrusted parser small.

Little-endian, format version 1.

- Header (20 bytes): magic `CA11`, version `u16`, flags `u16` (bit 0
  `truncated`, others rejected), generation `u64`, node count `u32`.
- Node (44 fixed bytes): id `u64`, role `u8`, value marker `u8` (bit 0 a
  value, bit 1 a selection, which needs a value; other bits rejected),
  actions `u16`, states `u32`, x `i32`, y `i32`, width `u32`, height `u32`,
  child count `u32`, label length `u32`, value length `u32` (0 without a
  value). Then the child indices (`u32` each), the label, the value, and
  with a selection its anchor and caret (`u32` each, byte offsets on
  character boundaries of the value).
- Role and `Action` wire codes are explicit. Roles count from 0 in the
  order above. Actions are `activate` 1, `long_press` 2, `set_value` 3,
  `focus` 4, and `scroll_into_view` 5. 0 is never an action.
- Limits: `MAX_SNAPSHOT_BYTES` 1 MiB, `MAX_NODES` 8192, `MAX_DEPTH` 64
  levels with the root as level 1, `MAX_STRING_BYTES` 4096, and
  `MAX_CHILDREN` = `MAX_NODES - 1`.
- `decode` checks every length against the remaining input and the limits
  before it allocates. It rejects invalid UTF-8, unknown roles and flag
  bits, child indices out of range, the root listed as a child, a child
  listed twice, unreachable nodes and cycles, depth over the limit, an
  empty snapshot, a selection without a value or off a character
  boundary, and trailing bytes. It walks the tree iteratively and
  never panics. `encode` refuses anything `decode` would reject, and
  `decode(encode(x)) == x`.
- `sanitize(&mut snapshot, SanitizePolicy { drop_private })` spreads
  `secret` and `private` to every descendant. Secret nodes lose `value`,
  `selection`, and `set_value`. With `drop_private`, a private node keeps only its id,
  role, rect, the `private` (and `secret`) flag, and the label `Private`.
  It loses its value, actions, and subtree. `is_spoofing_char` characters
  are stripped from labels and values: controls (`Cc`), every format
  character (`Cf`, hand-written ranges: U+00AD, U+0600–U+0605, U+061C,
  U+06DD, U+070F, U+0890–U+0891, U+08E2, U+180E, U+200B–U+200F,
  U+202A–U+202E, U+2060–U+2064, U+2066–U+206F, U+FEFF, U+FFF9–U+FFFB, and
  the supplementary ones), tag characters U+E0000–U+E007F, and variation
  selectors U+FE00–U+FE0F and U+E0100–U+E01EF. Tab, CR, LF, U+2028, and
  U+2029 become spaces, except in `TextArea` values, which keep line
  breaks as `\n` (CRLF, CR, U+2028, and U+2029 become one `\n`). The
  selection's offsets move with the text as characters are stripped or
  replaced and as the value is truncated; an offset that was not on a
  character boundary drops the selection. `clean_line(text, max)` is the
  one-line cleaner; the broker uses it for window titles and app ids too. Unreachable nodes are
  dropped and the rest re-indexed in order. The result is valid even when
  the input was not.

Snapshots travel in sealed memfds. `crystal_sys::shm::sealed_memfd(name,
bytes)` creates one (`sealable_memfd`, write, `seal`: shrink, grow, write,
and seal). `shm::read_sealed(file, size, max)` refuses a file without all
four seals (`shm::is_sealed`), a `size` over `max`, or a file shorter than
`size`, then reads with positioned I/O. Nothing maps a peer's memfd.

### Actions

`a11y::perform(&Tree<Msg>, node_id, Action, value: Option<&str>) ->
Result<Option<Msg>, Refusal>` looks up the node and returns its own `Msg`:
the click for `Activate`, the long press for `LongPress`, and the slider's
change message for `SetValue` (`0.25` or `25%`). `Focus` returns `Ok(None)`,
and the runner moves keyboard focus. `ScrollIntoView` is not offered yet.

`a11y::perform_at(&Tree, generation, ..)` is what the runner calls: it
refuses with `Stale` unless `tree.semantic_revision() == generation`, the
generation of the snapshot the consumer read the node from. Unkeyed node
ids are positional hashes, so after a rebuild the same id can name another
control, or one that moved under a `Private` or `Secret` ancestor; the
generation check covers both.

`Refusal` is `Unknown`, `Disabled`, `Unsupported`, `Secret`,
`InvalidValue`, or `Stale`. `Unknown` covers no node with the id or more than one.
`Unsupported` means the action is not in the node's flags. `Secret` covers
`SetValue` on a secret node or anything inside a secret subtree.
`InvalidValue` covers a value over 4 KiB or one that does not parse. Editors
take no `SetValue`. Activation and focus inside a secret subtree are
allowed in the app, and the compositor gates the agent (I6). The app-side
rules do not depend on the consumer's kind, which the app never learns. The runner answers
`performed` with `unknown` for `Unknown` or an unknown action code, and with
`refused` otherwise. It then delivers the message through the same `update`
path as a click. No input event is synthesised.

## Protocol (`protocols/crystal_a11y_v1.xml`)

Two interfaces. Message names are normative. Argument encoding follows the
existing Crystal protocols. The XML is the reference for argument order,
enums (`action`, `performed`, `kind`, `outcome`, `reason`, `error`), and
protocol errors. Node ids, window ids, and generations are 64-bit and
travel as `_lo` and `_hi` `uint` pairs. Window ids are compositor-assigned
and never reused while the compositor runs. The protocol is unreleased, so
these changes were made in v1.

### `crystal_a11y_provider_v1`: announced to every client

The app side. Every `crystal-ui` app binds it when present.

- request `destroy`
- event `subscribe(surface, on)`: start or stop reporting changes for a
  surface.
- event `snapshot_request(serial, surface)`
- request `snapshot(serial, fd, size)`: a sealed memfd holding the encoded
  snapshot. A missing seal is a protocol error. Bytes that fail to decode
  fail the request with outcome `invalid`.
- request `changed(surface)`: sent at most once per committed frame while
  subscribed, and never for changes confined to secret content.
- event `perform(serial, surface, node_lo, node_hi, generation_lo,
  generation_hi, action, value)`: the app refuses unless its tree is still
  at that generation.
- request `performed(serial, result)`: `ok`, `refused`, or `unknown`.
- request `set_private(surface)`: the whole surface is private; sent before
  its first commit. The agent never sees the window. It cannot be undone.
- Serials count per app.

### `crystal_a11y_consumer_v1`: announced only on consumer connections

- request `hello(kind)`: must match the kind the compositor spawned the
  connection for (`screen_reader` or `agent`). A mismatch is a protocol error.
- event `window(window_lo, window_hi, app_id, title, trusted, focused)`,
  event `window_removed(window_lo, window_hi)`, and event `focus(window_lo,
  window_hi)` (0 for none)
- request `subscribe(window_lo, window_hi, on)` (a window not in this
  consumer's list is answered `window_removed`) and request
  `snapshot(serial, window_lo, window_hi)`
- event `snapshot(serial, fd, size)`: the compositor re-reads the app's
  snapshot, validates it, applies I3 and I4, and writes a fresh sealed memfd.
  It never forwards the app's descriptor.
- event `changed(window_lo, window_hi)`: at most one per window per 100 ms
- request `perform(serial, window_lo, window_hi, node_lo, node_hi,
  generation_lo, generation_hi, action, value)`: the generation is the
  header generation of the snapshot the node came from
- event `result(serial, outcome)`: `ok`, `refused` (also: generation not the
  latest delivered snapshot's), `denied` (a window the consumer can see but
  not act on, or a node or action its table lacks), `unknown` (no such
  window in this consumer's list, whether hidden or missing), `timeout`,
  `invalid` (the app's snapshot failed validation), or `busy` (too many
  requests pending). It also answers a failed `snapshot`.
- event `denied(window_lo, window_hi, reason)`: a window this consumer
  could see became blocked (`locked`, `disabled`, `policy`, or `private`)
  while it was subscribed, waiting on a request, or had a snapshot queued.
- event `command(command)`: screen reader only. A Super+Alt key the
  compositor kept from apps for the reader (see "Screen reader"). The wire
  constants of both interfaces live in `crystal_wayland::a11y::wire`.
- Any request before `hello`, a second `hello`, or a `hello` kind mismatch
  is a protocol error.

## Compositor broker (`crystal-comp`)

The broker is `crates/crystal-comp/src/a11y.rs` (`A11yHub`), shared by the
inner server's client threads. Wire handling is in `inner.rs`
(`dispatch_a11y_provider`, `dispatch_a11y_consumer`, `send_a11y_state`). All
of it lives in the core. The backend never matters.

### Consumers and supervision (I1, I2, I10)

- `main.rs` spawns a consumer only while configuration enables it:
  `accessibility.screen_reader` for `crystal-reader`, `assistant.enabled` for
  `crystal-agent`. Both names are compiled in (`ConsumerKind::executable`) and
  resolved next to the compositor by `a11y::consumer_executable`. A path
  that is not absolute (the compositor's own path is unknown) is refused
  instead of searched in `PATH`. No environment variable, argument, or
  config key can name another binary. Consumers are not spawned in
  `--deterministic` runs.
- **Root-owned install (H1).** `consumer_executable` refuses
  (`PermissionDenied`) unless `crystal_sys::fs::root_owned_file` accepts the
  binary: an absolute path whose last component is not a symbolic link,
  resolving to a regular file owned by uid 0 and not group- or
  world-writable, with every directory above it, on the given and the
  resolved path, owned by uid 0 and not group- or world-writable. The
  supervisor logs the refusal once and does not retry until the consumer is
  switched on again. A secure install lives in a root-owned directory such
  as `/usr/lib/crystal`; `session/install.sh` installs into
  `~/.local/lib/crystal`, which gets no consumers. `--insecure-dev-consumers`
  (a compositor flag only) skips the check and prints a warning.
- The spawn follows `spawn_shell`: a socketpair, the client end as fd 3, and
  an environment built from scratch (`env_clear`, then
  `a11y::consumer_environment`): `HOME`, `USER`, `LOGNAME`, `LANG`,
  `LANGUAGE`, `LC_*`, `TZ`, the `XDG_*` base and runtime directories, and
  `DBUS_SESSION_BUS_ADDRESS` from the compositor; `PATH=/usr/bin:/bin`;
  `CRYSTAL_A11Y_FD=3`; `CRYSTAL_A11Y_KIND=screen_reader|agent`. Nothing else
  (`LD_PRELOAD`, `LD_LIBRARY_PATH`, `WAYLAND_DISPLAY`, ...) is inherited.
  `spawn_with_fd` clears close-on-exec explicitly when the source descriptor
  already is 3.
- Every consumer must start with `crystal_sys::net::take_a11y_consumer()`,
  first in `main`: it reads and checks `CRYSTAL_A11Y_FD` and
  `CRYSTAL_A11Y_KIND`, removes both from every child started through
  `crystal_sys::process` (the consumer's own environment is left alone:
  changing it is unsound once threads run), and takes descriptor 3 as a
  close-on-exec duplicate (closing 3), so nothing the consumer starts
  inherits the connection or its address. `InnerServer::attach_a11y_consumer(stream, kind)`
  registers the connection's kind before its thread starts. `hello` must
  repeat that kind.
- Only these connections are offered `crystal_a11y_consumer_v1`. The public
  socket, the shell, and the desktop never see it, and binding it by number
  elsewhere is the "invalid registry bind" error. Every connection, including
  the shell and desktop, is offered `crystal_a11y_provider_v1`.
- `ConsumerSupervisor` reaps consumers through `SessionChild` (exit
  descriptor in the poll set) and restarts them with the shell's backoff
  (100 ms doubling to 8 s). If the binary is missing (`NotFound`), it logs
  once and does not retry until the consumer is switched on again. A missing
  consumer costs no timer and no wakeup.
- `ConfigWatcher` changes apply live. Switching a consumer on spawns it.
  Switching it off calls `close_a11y_consumers(kind)`, which drops the
  consumer's subscriptions and pending requests at once and wakes its thread
  to disconnect. The process is then killed and reaped. `set_a11y_policy`
  pushes the new policy, and every consumer re-checks its windows on its next
  send step.

### Identity (I4)

- Window ids are assigned by the hub when a surface first enters the shared
  surface list (`commit_buffer`, `inserted`). Each mapping gets a new 64-bit
  id, and ids are never reused (2^64 mappings cannot be reached). The hub
  drops the id on unmap (`window_gone(.., alive = true)`, which tells the app
  `subscribe(surface, 0)`), on `wl_surface.destroy` (`alive = false`, which
  sends nothing that could name a reused object id), and on disconnect.
- Windows are every client's toplevels, plus the trusted peers' shell
  surfaces (panels, tray popups, notifications, overlays, desktop). Popups
  and subsurfaces are not windows in this stage.
- `window` events take `app_id`, `title`, and `focused` from the
  compositor's surface list and keyboard focus. They are cleaned with
  `clean_line` (the snapshot cleaner) and cut to 4096 bytes. `trusted` is 1
  only for the shell and desktop connections (`SHELL_CLIENT`,
  `DESKTOP_CLIENT`).
- `crystal_app` is fixed per connection when it is accepted. The compositor
  reads the peer's executable with `crystal_sys::net::peer_executable`:
  where the kernel has `SO_PEERPIDFD` (Linux 6.5), it takes the peer's
  pidfd from the socket, reads the pid from `/proc/self/fdinfo`, resolves
  `/proc/<pid>/exe` through `process::launch_origin`, and then checks with
  `pidfd_send_signal(0)` that the pidfd's process still runs, so a reused
  pid never lends its executable. Older kernels have only the
  `SO_PEERCRED` pid, which can be reused, so there no peer counts as a
  Crystal app. The executable must sit in the compositor's own
  directory (`a11y::is_sibling`) and, like the compositor itself, be a
  root-owned install (`a11y::is_crystal_executable`). A compositor that is
  not a root-owned install has no Crystal directory at all
  (`a11y::trusted_directory`), so the agent's default allow-list is empty.
  AppImage mounts and deleted executables never match. It never reads
  `app_id`. The trusted peers count as Crystal apps. Only the agent's policy
  uses it.
- **Limits of `crystal_app`.**
  - A process can connect and then `exec` a Crystal binary while a forked
    child keeps the socket: the pidfd then names a process that really runs
    the Crystal binary.
  - Before Linux 6.5 there is no pidfd to check, so no connection counts
    as a Crystal app there.
  - Every root-owned file in the install directory counts, including
    helpers.
  - Bind mounts and mount namespaces can show a path other than the one
    the file was installed under; the root-owned check still applies to
    whatever the path resolves to.

  `crystal_app` is a policy hint for the agent's default allow list (A2 is
  out of scope for it, like `app_id`), not an authentication boundary. A
  later stage should mark apps the session launched itself.

### Broker state and bounds (I7)

The hub holds no tree. Per client it keeps:

- whether a provider is bound;
- surface subscription counts;
- the surfaces the app was last told about;
- its own serial counter;
- the surfaces it declared private (`set_private`);
- per subscribed surface, when a `changed` was last forwarded and whether
  one is held;
- a provider event queue (requests are bounded by the pending limit, and
  subscribe changes are diffed, never queued);
- up to 256 expired serials, so late answers are dropped quietly instead of
  being `bad_serial`.

Per consumer it keeps:

- its kind and hello state;
- its subscribed window ids;
- its event queue, with `changed` coalesced to one per window;
- for at most 8 windows, the action table of the latest snapshot delivered
  to it: that snapshot's generation and node ids with the actions they
  offer. For the agent, secret and private nodes are left out of the table,
  and no node offers `focus`. The table is at most 8192 entries.

Globally it keeps:

- the pending requests, at most 16 per consumer and at most 4 per consumer
  and app, each with a 2 s deadline;
- the window id map, and the windows remembered as private;
- per consumer kind, until when the reading indicator stays on.

### Requests and answers

- **Snapshots.** A consumer `snapshot` is checked against policy. The hub
  then sends a fresh serial to the owning app (`snapshot_request`), from
  that app's own counter. Nothing sent to an app names the consumer or its
  kind, or reveals how often other apps are asked.
- **The app's answer.** It must name a serial pending for that same client
  and operation, or it is `bad_serial`. A memfd without all four seals is
  `unsealed`. A size over 1 MiB or past the end of the file is `too_large`.
  For both errors the consumer gets `invalid` before the app is disconnected.
- **Rebuilding.** The bytes are read with positioned I/O (`read_sealed`,
  never `mmap`) on the app's own thread, without the hub lock. They are
  decoded: a failure is outcome `invalid`, not a protocol error. Then they are
  sanitised with `drop_private` for the agent. Secret values are dropped a
  second time. For the agent, `focus` is removed from every node and
  `focused` from secret nodes. Finally the snapshot is re-encoded into a new
  sealed memfd. A snapshot whose root is private, or whose every top-level
  node is, marks the window private for good, whoever asked; an agent
  snapshot of it is `denied` (reason `private`), and the window leaves the
  agent's list (`window_removed`).
- **Perform.** A consumer `perform` must carry the generation of the latest
  delivered snapshot of that window, or it is `refused` without reaching
  the app. It must name an action that snapshot offered on that node, or it
  is `denied`. After sanitising, secret nodes never offer `set_value`, and
  the agent's table holds no secret or private node and no `focus`. The app
  gets the generation too and refuses (`Stale`) when its tree moved on.
  `performed` maps to `ok`, `refused`, or `unknown`. Any other value is
  `refused`.
- **Changes.** `changed(surface)` must name one of the app's own
  `wl_surface`s. Only the first per commit counts. Up to 8 per commit are
  ignored, and more is the `flood` protocol error. At most one per window is
  forwarded per 100 ms (`CHANGE_INTERVAL`): a sooner one is held, and the
  app's thread forwards it when the interval ends (its only broker deadline,
  armed only while a change is held). The change reaches only the consumers
  subscribed to that window, coalesced. Unsubscribed surfaces' changes go
  nowhere.
- **Timeouts.** Each consumer thread polls with the earliest deadline of its
  own pending requests, and with no timeout when none are pending. Expiry
  answers `timeout` and remembers the serial as expired. Disconnects cancel
  the same way.
- **Cancelling.** Every path that ends a pending request (timeout, lock,
  switch-off, disconnect, unmap, provider destroyed, policy change) also
  removes its `snapshot_request` or `perform` from the app's queue if it was
  not sent yet, so a cancelled action never runs.

### Policy (I6)

Policy is checked on every `subscribe`, `snapshot`, and `perform`, on every
window-list update, and again when an answer arrives. The window must still
be the same surface and still be allowed, or the consumer gets `unknown`, or
`denied` with a reason. A request for a window outside the consumer's list
is `unknown` and sends no `denied`, exactly as for a window that does not
exist, so the answers reveal nothing about other windows.

| Condition | Screen reader | Agent |
|---|---|---|
| Locked, blanked, or inactive VT | denied `locked`; while locked on an active output, only the lock screen | denied `locked` |
| Consumer switched off | denied `disabled` | denied `disabled` (`assistant.enabled = false`) |
| Trusted shell or desktop surface | read and act | hidden (never read or acted on) |
| `app_allowed(app_id, crystal_app)` false (includes `read_windows = false`) | read and act | hidden (`policy`) |
| Settings or task manager without an `allow_apps` entry | read and act | hidden (`policy`) |
| `act = false` | — | perform `denied`, reading unaffected |
| Window root private, or declared with `set_private` | read | hidden (`private`) |
| Secret node | read without value, no `set_value` | read without value or focus state, no action |
| Any node | all offered actions | no `focus` |

"Hidden" windows are not in the consumer's list and answer `unknown`; a
window that becomes hidden while the consumer follows it sends `denied`
with the reason in brackets.

- The gate is `InnerServer::set_a11y_gate(locked, output_active)`. It is set
  once per main-loop pass, before the loop can skip ahead for buffered
  input, and immediately when the lock engages. Closing it ends every
  subscription with `denied(locked)` and tells apps `subscribe(surface, 0)`.
  It answers every pending request `denied` (taking them back from the
  apps' queues), answers every snapshot already rebuilt but not yet sent
  `denied` instead, drops queued `changed`, and clears the action tables.
  Consumers then see an empty window list until it reopens.
- `set_a11y_policy` applies a new policy at once: it cancels every pending
  request (`denied`), and for windows the new policy blocks it ends
  subscriptions with `denied`, drops action tables (also when `act` turned
  off), and answers queued snapshots `denied`. Consumers snapshot again.
- The lock screen is drawn by the compositor itself (`lock.rs`).
  `LockScreen::a11y_tree` builds its public tree: a heading "Locked:
  <user>", the time, the password field (`TextField`, secret and focused,
  never a value or selection, so typing changes nothing), a live status
  line (checking, the error, or the hint), the media state, and the info
  lines. Node ids are fixed, and the tree is sanitised. The main loop hands
  it to the hub after every gate update (`set_a11y_lock_screen`); the
  generation moves only when the tree changes, which sends `changed`.
- While the session is locked on an active output, the hub serves that
  tree to screen readers as one trusted window (a fresh window id per lock,
  app id `crystal-lock`, title `Lock screen`), and their window list holds
  only it. Snapshots are answered from the compositor's own tree; every
  `perform` is `denied`. The agent is never served it, and blanking or a VT
  switch closes it like every other window. While the lock is shown the
  compositor keeps Super+Ctrl+Enter and the Super+Alt reader keys from the
  lock screen's key handler (`LockKeys`), so the reader can be switched on
  and its commands work there.
- The agent never reads shell surfaces in this stage. The clipboard history,
  notifications, and panels show other apps' content and would otherwise
  bypass `deny_apps`.

### Reading indicator (I8)

`crystal_shell_v1.a11y_reading(active, kinds)` (opcode 10, no version bump:
the shell ships with the compositor) goes to the shell connection only.
`kinds` holds bit 0 for the screen reader and bit 1 for the agent. A kind
reads while it has a subscription or any pending request (snapshot or
perform), for `READING_LATCH` (5 s) after its last subscribe, unsubscribe,
snapshot, perform, or delivered snapshot, and, for the agent, whenever it
is connected (after `hello`) and the gate is open, since it receives the
window list. The event is sent whenever that set changes, and nothing is
sent before the first read. The latch expires on a deadline the shell's
connection thread arms only while a latch holds. The shell draws it in the
taskbar (`taskbar::reading_indicator`, `ui_design_spec.md`, Taskbar): the
universal-access figure for the screen reader, an eye for the agent, in
`accent`, with an accessible label. Only this event drives it.

### Energy

- With no consumer, an app's send step costs one uncontended lock, no event
  is sent, and no timer exists.
- A consumer thread arms a deadline only while it has a pending request.
- An app thread arms one only while a rate-limited `changed` is held.
- The shell's thread arms one only while a reading latch holds.
- The main loop adds only the consumers' restart deadlines and exit
  descriptors.

## Testing

- `crystal-ui` unit tests: role and label defaults, secret redaction (a masked
  field never appears in the encoded snapshot), `Private` propagation, limit truncation,
  `perform` returning the node's own `Msg`, and refusals.
- Compositor tests with an in-process test consumer on a socketpair
  (`crystal-comp/src/inner/a11y_tests.rs`, plus hub unit tests in
  `src/a11y.rs`):
  - the consumer global is absent on the public socket and on the shell
    connection;
  - `hello` rules: missing, repeated, and kind mismatch;
  - identity comes from the compositor, and `crystal_app` comes from the
    executable, not the `app_id`;
  - nothing is served while locked or blanked;
  - the agent is denied by default, and its policy matrix;
  - the agent loses private subtrees, and no `value` reaches any consumer on
    secret nodes;
  - unsealed, oversized, and malformed snapshots are contained;
  - `bad_serial`;
  - flooding is coalesced, then disconnected;
  - the pending bound answers `busy`, and timeouts fire only while requests
    are pending;
  - disconnecting or switching off a consumer ends its subscriptions;
  - the reading indicator turns on and off;
  - `perform` round trips, and is gated by the action table and the
    generation;
  - the security-review regressions listed below.
- Idle check: with no consumer, `voluntary_ctxt_switches` does not grow.

## Screen reader (`crates/crystal-reader`)

`crystal-reader` is the screen reader consumer. `main.rs` spawns it while
`accessibility.screen_reader` is on (Refract › Accessibility, or
Super+Ctrl+Enter, which flips and saves the same key).

- **Start.** `take_a11y_consumer` first, then `wl_display.get_registry`
  and a `sync` to bound the wait, bind `crystal_a11y_consumer_v1`, and
  `hello(screen_reader)`. It says "Screen reader on".
- **Energy.** One poll on the compositor connection and the speech
  backend's descriptor, with no timeout. It arms no timer. Snapshots are
  requested only for the window being read, after a `changed`, and at most
  one is in flight: changes during it cause one more request afterwards.
- **Memory.** It keeps the window list, the latest snapshot of the one
  window being read, and per snapshot the focused node and the text of up
  to 256 live regions. Speech queues hold at most 32 utterances, and a
  "say all" at most 32 KiB.
- **Following focus.** A `focus` event starts reading that window
  (subscribe, snapshot) and stops reading the last one. The first snapshot
  speaks the window title and app (the last part of a dotted app id) and
  the focused node. Later snapshots speak a focus move (the new node), and
  for the same focused node a new label, a state flip (on/off, checked,
  expanded/collapsed, selected, unavailable), an edit, a caret move or
  selection change in an editor, or a new value. Secret nodes arrive
  without a value or selection, so typing into them says nothing. Focus
  speech interrupts what is being said.
- **Editors.** An edit is the difference around the common start and end.
  Typing echo (`reader_echo`) speaks the inserted character, the word that
  a separator just ended, or both, or nothing; a paste (more than one
  character) is always spoken, and a deletion says "deleted" and the text
  unless echo is off. With the value unchanged, a selection that grew says
  the added text and "selected", one that shrank the removed text and
  "unselected" (over 200 bytes: the number of characters); a collapsed one
  "unselected". A caret move to another line says the line (or "blank"),
  one character the character (spaces and punctuation by name, "end of
  line" past the end), and further the word at the caret.
- **Live regions.** Nodes with the `live` state and `Alert` nodes: when the
  text of the node and its subtree changes, it is queued after any focus
  speech, never on the window's first snapshot.
- **Describing a node.** Label, role name (none for labels, cells, list
  items, and custom nodes), `protected` for secret nodes or else the value
  (`blank` for an empty editor), the state words above, and a list's item
  count. An unlabelled node speaks its subtree's text.
- **Commands.** While a screen reader has said hello, is switched on, and
  the gate is open (`A11yHub::reader_listening`), the compositor keeps
  Super+Alt with these keys from apps (press and release) and sends
  `crystal_a11y_consumer_v1.command` (`wire::command_for_key`, at most 32
  queued). Otherwise the keys reach apps as before.

  | Super+Alt + | Command |
  |---|---|
  | Right / Left | Next / previous item |
  | Home / End | First / last item |
  | Up | Repeat the item |
  | Down | Say all from the item (the cursor ends on the last item spoken) |
  | Enter | Activate the item (or focus it when it cannot be activated) |
  | Space | Move keyboard focus to the item |
  | H / Shift+H | Next / previous heading |
  | W | Where am I: the window and the focused item |
  | Page Down / Page Up | Read the next / previous window without moving focus |
  | Escape | Stop speech |

  Items are the nodes, in pre-order, that have text or a value or offer an
  action, or are controls. The review cursor follows focus, and otherwise
  stays on its node while that node exists. Actions carry the generation
  of the snapshot the node came from; a refused one says "Not available",
  a timed-out or busy one "Not responding".
- **Speech** (`crystal_sys::speech`). speech-dispatcher's SSIP socket under
  `XDG_RUNTIME_DIR` (never `SPEECHD_ADDRESS`), with client name
  `user:crystal-reader:main` and priority `message`. `SPEAK` is pipelined,
  interrupting speech sends `CANCEL SELF` first, and text is one line with
  a leading dot doubled, so it can never end the data or add a command.
  Replies are read only when the socket is readable. When the socket is
  missing, `speech-dispatcher --spawn` runs once; its exit (a descriptor in
  the poll set) triggers the next connect. Without it, espeak-ng runs per
  utterance with the text on standard input (never an argument), a voice
  from the locale, and its exit in the poll set; interrupting kills and
  reaps it. With neither, the reader logs once and stays silent, trying
  the dispatcher again on each utterance.
- **Settings.** `reader_rate`, `reader_voice`, and `reader_echo`
  (Refract › Accessibility) are read at start and applied live through a
  config watcher in the same poll set. Rate maps to SSIP `SET SELF RATE`
  (Slowest −60, Slow −30, Normal 0, Fast 40, Fastest 80) or the espeak-ng
  word rate; voice to `SET SELF VOICE_TYPE FEMALE1`/`MALE1` or the
  espeak-ng variant `+f3`/`+m3` (Default reconnects to the dispatcher's
  own voice).
- **Lock screen.** The lock window is trusted, so it is introduced by its
  title alone ("Lock screen"), and then the password field.

Tests: `crystal-reader` `review::tests` (announcements, navigation, say
all bounds, actions, coalescing, windows, edits, caret moves, selections,
typing echo), `speech::tests` (SSIP escaping, client names, voices, a
dispatcher on a socketpair), `main::tests::settings_come_from_the_preferences`;
crystal-wayland `a11y::tests::selections_round_trip_and_must_sit_on_character_boundaries`
and `sanitizing_moves_the_caret_with_the_text_and_drops_it_on_secrets`;
crystal-ui `a11y::tests::editors_export_the_caret_and_selection_but_masked_ones_do_not`;
crystal-comp `a11y::tests::the_lock_screen_is_read_only_by_the_screen_reader`,
`inner::a11y_tests::the_lock_tree_hides_the_password_and_ignores_typing`,
crystal-comp `a11y::tests::reader_commands_reach_only_listening_screen_readers`,
`inner::tests::screen_reader_keys_reach_only_a_listening_reader`, and
`inner::a11y_tests::protocol_arguments_match_the_xml` (opcode order).

## Later stages

1. An AT-SPI bridge for third-party apps: they export to a private bus only
   Crystal's bridge can reach, and `crystal-reader` reads them as
   `crystal_a11y_v1` nodes. No other screen reader or AT client is allowed.
2. App intents: declared high-level verbs.
3. The agent consumer: model over loopback by default, an action journal with
   undo, and confirmations drawn by the shell.
4. A system context index.

## Security review (2026-11-26)

Findings of the review of this stage and how each was resolved. The tests
named here fail without the fix.

| # | Finding | Resolution | Tests |
|---|---|---|---|
| H1 | Consumers and `crystal_app` trusted any file in a user-writable install directory (`~/.local/lib/crystal`): any process of the user could drop `crystal-reader` and gain full screen-reader access | `crystal_sys::fs::root_owned_file` (new OS API: Linux, LunaOS gap, parity, `PORTING.md`). Consumers spawn only from a root-owned install; otherwise the refusal is logged once and nothing spawns. A non-root-owned compositor has no Crystal directory, so `crystal_app` is false for everyone; each sibling must be root-owned too. Override only with `--insecure-dev-consumers` (loud warning) and `cfg(test)`. Consumers get an allowlisted environment. README, `session/install.sh`, and this spec say a secure install is root-owned (`/usr/lib/crystal`) | crystal-sys `root_owned_file_refuses_user_files_links_and_writable_directories`; `a11y::tests::crystal_apps_and_consumers_need_a_root_owned_install`, `consumers_inherit_only_an_allowlisted_environment`; `inner::a11y_tests::window_identity_comes_from_the_compositor` |
| M1 | `perform` carried no generation; positional ids could name a different node (or one now private or secret) after a rebuild | `generation_lo/hi` on consumer and provider `perform`. The compositor refuses (`refused`) a generation other than the action table's; the app refuses (`Refusal::Stale`) unless `semantic_revision` equals it. App rules stay kind-independent: `set_value` on secret is always refused, and ancestry changes are covered by the generation | `a11y::tests::perform_needs_an_action_the_latest_snapshot_offered`; crystal-ui `actions_from_an_old_generation_are_refused`, `provider_answers_only_when_asked_and_never_leaks_secrets`; `inner::a11y_tests::secret_values_never_reach_consumers_and_the_agent_loses_private_subtrees` |
| M2 | Cancelled requests stayed in the app's event queue and ran after lock, switch-off, deny, or unmap; closing the gate kept rebuilt snapshots | `cancel` and `remove_consumer` take the event back. `set_policy` cancels pending requests and drops the tables and subscriptions of blocked windows (with `denied`). Closing the gate answers queued snapshots `denied` and drops queued changes | `a11y::tests::cancelled_requests_are_taken_back_from_the_app`, `policy_changes_drop_tables_and_subscriptions_of_blocked_windows` |
| M3 | The indicator reflected only instantaneous state, missed performs and the agent's window list, and was not drawn | 5 s latch per kind, with a shell-thread deadline only while latched; performs and a connected agent count; the taskbar draws it with labels, as `ui_design_spec.md` describes | `a11y::tests::the_reading_indicator_latches_and_counts_actions_and_the_agent`; `inner::a11y_tests::one_off_reads_keep_the_reading_indicator_on`; crystal-shell `reading_indicator_follows_the_compositor` |
| M4 | The agent could move focus to a public field while the user typed a password | No `focus` in the agent's snapshots or table; `focused` hidden on secret nodes for the agent. The screen reader keeps focus | `a11y::tests::perform_needs_an_action_the_latest_snapshot_offered`; `inner::a11y_tests::secret_values_never_reach_consumers_and_the_agent_loses_private_subtrees` |
| M5 | Masked typing moved the revision: one `changed` per keystroke | Changes confined to a masked editor or a secret subtree move the revision only for structure and focus | crystal-ui `secret_typing_does_not_move_the_revision`, `typing_a_password_reports_nothing` |
| M6 | One app could hold all 16 of a consumer's pending slots; `changed` was limited only per commit | At most 4 pending per consumer and app. Forwarded `changed` at most once per window per 100 ms, with a trailing deadline only while one is held | `a11y::tests::pending_requests_are_bounded_per_consumer_and_per_app`, `changes_are_rate_limited_per_window`; `inner::a11y_tests::changes_are_rate_limited_with_a_trailing_one`, `pending_requests_are_bounded_and_time_out_only_while_pending` |
| L1 | The sanitizer missed invisible format, tag, and variation characters, line separators, and CR, in two copies | One `crystal_wayland::a11y::is_spoofing_char` and `clean_line` (hand-written `Cf` ranges, tags, variation selectors; CR, U+2028, and U+2029 become spaces); the broker uses it | crystal-wayland `invisible_format_tag_and_variation_characters_are_stripped`; `a11y::tests::window_text_loses_controls_bidi_and_invisibles_and_is_bounded` |
| L2 | Private-root windows stayed in the agent's list with their titles | A window is remembered as private once any snapshot shows a private root (or an all-private top level). Apps can declare it with `set_private(surface)` before the first commit, and crystal-ui does for a `Private` root | `a11y::tests::private_windows_are_hidden_from_the_agent`; `inner::a11y_tests::surfaces_declared_private_never_reach_the_agent`; crystal-ui `private_roots_are_detected` |
| L3 | `denied` for hidden windows was an existence oracle | Windows outside the consumer's list answer `unknown` (subscribe: `window_removed`). `denied` remains only for visible windows it cannot act on, or ones that became blocked while it followed them | `a11y::tests::hidden_windows_are_indistinguishable_from_missing_ones`, `agent_policy_matrix` |
| L4 | One serial counter for all apps leaked agent activity | Per-app serial counters; pending requests keyed by app and serial | `a11y::tests::serials_are_counted_per_app` |
| L5 | `u32` window ids could be exhausted | 64-bit ids on the wire (`window_lo/hi`) | `a11y::tests::window_ids_go_past_u32`; `inner::a11y_tests::protocol_arguments_match_the_xml` |
| L6 | `crystal_app` could be spoofed through pid reuse, exec, or bind mounts | Partly fixed. `net::peer_executable` uses `SO_PEERPIDFD` and checks the pidfd is still alive after reading the path, which closes pid reuse on Linux 6.5 and later; older kernels get no Crystal apps at all; with H1, only root-owned installs count. `exec` after connect remains, as listed under "Limits of `crystal_app`" | crystal-sys `peer_executable_names_the_connecting_process`, `process_descriptors_stop_naming_exited_processes` |
| L7 | Settings was readable by the agent by default | `crystal-refract` and `crystal-quartz`, recognised by executable, need an exact `allow_apps` entry; the lock screen and shell surfaces stay denied | `a11y::tests::sensitive_crystal_apps_need_an_explicit_allow` |
| L8 | Under sustained input the main loop skipped the gate (`has_buffered_work` then `continue`), and the gate did not purge queued snapshots | `set_a11y_gate` now runs before that `continue`; purging as in M2 | The M2 tests. The main-loop ordering has no unit test because the loop needs a real backend |
| fd 3 | Consumers could leak descriptor 3 and the `CRYSTAL_A11Y_*` variables to their children; `dup2(3, 3)` kept close-on-exec | `crystal_sys::net::take_a11y_consumer` (called first in `main`) hides the variables from every child started through `crystal_sys::process` and takes fd 3 close-on-exec. `spawn_with_fd` clears `FD_CLOEXEC` when source and target are the same | crystal-sys `a11y_consumer_variables_name_descriptor_3_and_a_consumer`, `spawn_with_fd_keeps_a_descriptor_already_at_its_target` |
