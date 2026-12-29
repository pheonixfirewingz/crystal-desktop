# Accessibility and Agent Specification

Status: groundwork and screen reader (`crystal-reader`) implemented; the AI agent consumer reuses the same channel under a stricter policy and has no binary yet.

- **Zero-cost idle:** With no consumer running, apps build no semantic snapshots, send no messages, and arm no timers; the compositor holds no semantic state.
- **On-demand snapshots:** Apps report changes only while a consumer subscribes to a surface (coalesced to ≤1 per committed frame). Snapshots are built on request, written once into a sealed memfd, and dropped after send.

## Threat Model

**Assets:** (1) displayed UI content (documents, messages, filenames, terminal output); (2) secrets (passwords, lock screen, keys/tokens); (3) the power to act (any `Msg` an app accepts).

| Attacker | Capabilities | Must Not Gain |
|---|---|---|
| **A1** Public Wayland client | Bind public globals, draw, send arbitrary bytes | Other apps' trees, actions in other apps, consumer status |
| **A2** Malicious Crystal app | Forge own tree, flood, send malformed/oversized snapshots, inject agent-targeted text | Effects outside own surfaces, impersonating shell/another app, crashing/stalling compositor or consumer |
| **A3** Hostile content in honest app | Inject arbitrary text into tree | Unapproved agent actions (prompt injection) |
| **A4** Local same-user process | Connect to sockets, call D-Bus, read env, edit user config | Consumer status via config, env, or socket connection |
| **A5** Buggy or compromised consumer | Send any consumer protocol request | Secret values, lock screen, policy-excluded apps, unconfirmed high-risk actions |

Out of scope: a same-user process that can already `ptrace` the compositor or a consumer. Crystal must not add an easier path—in particular, user-writable installs get no consumers (I2).

## Security Invariants

- **I1 No address, no access.** No listening socket, D-Bus name, or filesystem path grants tree access or actions. Consumers hold a pre-connected socketpair fd 3 created by the compositor at spawn (same model as `crystal_shell_v1`). `crystal_a11y_consumer_v1` is advertised only on those connections, never on the public socket.
- **I2 Fixed, root-owned consumer binaries.** The compositor spawns only compiled-in names next to its own executable (`a11y::consumer_executable`) when `crystal_sys::fs::root_owned_file` passes (uid 0, non-symlink leaf, every parent directory on given and resolved paths owned by uid 0 and not group/world-writable). Config can only toggle consumers on/off, never set a binary, path, or args. Only `--insecure-dev-consumers` (with warning) and `cfg(test)` bypass the check. Consumers start with an allowlisted environment.
- **I3 Secrets never leave the app.** `crystal-ui` redacts masked `TextField`s and `Sensitivity::Secret` subtrees before serialization: only role, explicit `Semantics::label`, and flags are exported—never text, value, selection, caret, or length. Actions cannot read or set secret values. The compositor strips `value`/`selection`/`set_value` on secret nodes as a second layer. Edits confined to secret content do not advance `semantic_revision` or emit `changed`.
- **I4 Compositor owns identity.** Every window's `app_id`, 64-bit window id, and `trusted` flag (shell/desktop) come solely from compositor state, never from app snapshots.
- **I5 Apps answer only the compositor.** Snapshot and action requests arrive only as events on an app's own Wayland connection; no client can name another client's surface.
- **I6 Per-request compositor policy.** Nothing is served while locked, blanked, or on an inactive VT—except the lock screen's public tree to the screen reader. The agent never sees the lock screen, shell/desktop surfaces, or `Sensitivity::Private` surfaces/subtrees, sees only policy-allowed windows (default: Crystal apps except sensitive ones; all denied when `assistant.enabled = false`), and never acts on secret nodes, shell surfaces, or moves keyboard focus. Hidden windows answer identically to nonexistent windows.
- **I7 Bounded everything.** Snapshots are read with positioned I/O from sealed memfds (never `mmap`). Limits: 1 MiB snapshot, 8192 nodes, 64 levels deep, 4 KiB string. Decoding is strict and non-panicking. Changes are coalesced and rate-limited per window; pending requests are bounded per consumer and per consumer+app.
- **I8 Visible when reading.** While a consumer subscribes, snapshots, or acts, for 5 s (`READING_LATCH`) afterwards, and whenever the agent is connected with the gate open, the compositor sends `crystal_shell_v1.a11y_reading` so the taskbar shows a reading indicator that apps cannot see or suppress.
- **I9 Untrusted text stays data.** All tree strings are untrusted. The agent marks tree text as data in model input; actions moving data out of the source app (cross-app paste, URL open, file write, network) require a shell-drawn confirmation the agent cannot draw, dismiss, or answer.
- **I10 Reaped and contained consumers.** Consumers run as supervised `SessionChild`s with backoff restart; protocol errors disconnect them. Any cancelled request (lock, switch-off, disconnect, unmap, policy change, timeout) is removed from the app's queue so it never runs.
- **I11 No pixels for agents.** Agents and apps use the semantic tree, never pixels. Pixels leave the compositor only via `crystal-capture`, spawned by the compositor like a consumer (I1, I2, fd 3, allowlisted env) with `crystal_capture_v1`; any other `crystal-capture` instance can only request a launch via `crystal_capture_launcher_v1`. No third-party capture (`ext_image_copy_capture_v1`, wlr-screencopy) or remote-desktop/input-capture portal is exposed. `crystal-capture` prompts the user per capture and never stores consent.

## Configuration (`crystal-config`)

Two optional objects in `config.json` (no `schema_version` bump):

```jsonc
"accessibility": {
  "screen_reader": false   // spawn crystal-reader
},
"assistant": {
  "enabled": false,        // master switch; false = no agent process
  "level": "on_request",   // "on_request" | "ambient"
  "read_windows": true,    // may read allowed windows' trees
  "act": false,            // may perform actions at all
  "allow_apps": [],        // extra app_ids beyond Crystal's own apps
  "deny_apps": []          // always excluded; wins over allow
}
```

Types: `AccessibilitySettings { screen_reader }`, `AssistantSettings { enabled, level: AssistantLevel, read_windows, act, allow_apps, deny_apps }`.

- **Fail-closed parsing:** Absent sections use defaults (all off). A non-object section, unknown key, or invalid field resets the entire section to default while the rest of the config still loads. `Config::validate` rejects invalid lists on save.
- **List bounds:** `allow_apps` and `deny_apps` hold ≤256 app ids of 1–255 bytes with no whitespace or control characters; duplicates are dropped.
- **Policy helper:** `AssistantSettings::app_allowed(app_id, crystal_app)` is false unless `enabled && read_windows`; case-insensitive `deny_apps` wins; then `crystal_app` (compositor-verified sibling executable, never `app_id`); then exact `allow_apps`. The compositor additionally requires an exact `allow_apps` entry for `a11y::AGENT_SENSITIVE_EXECUTABLES` (`crystal-refract`, `crystal-quartz`). `ConfigWatcher` applies changes live.

## Framework (`crystal-ui`) and Wire Codec (`crystal-wayland/src/a11y.rs`)

### Semantics and Export

Widgets report default `Role` and label from existing state; apps override via `Node::semantics(Semantics { .. })`, attach sibling captions via `Node::named` (used by `settings::row`, `stacked_row`, dialog toggles, Quick Settings sliders), or implement `CustomWidget::describe` for `Custom` widgets.

```rust
pub enum Role { Window, Group, Button, Toggle, Label, Heading, Image, TextField,
    TextArea, Slider, List, ListItem, Grid, Cell, Tab, TabList, Menu, MenuItem,
    Dialog, Alert, ProgressBar, Link, Custom } // wire codes 0..22 in order

pub enum Sensitivity { Public, Private, Secret }

pub struct Semantics {
    pub role: Option<Role>,
    pub label: Option<String>,
    pub description: Option<String>, // exported as `value` when node has no own value
    pub sensitivity: Sensitivity,
    pub live: bool,                  // alerts, progress, status lines
    pub checked: Option<bool>,       // toggles built from containers
}
```

`Role` is re-exported from `crystal_wayland::a11y::Role`; `Semantics` is stored on nodes as `Option<Box<Semantics>>`.

- `Secret` propagates to its subtree (masked `TextField` is `Secret` automatically). Secret nodes export role, explicit `Semantics::label`, and flags only—no widget text, value, selection, or length. Inside a `Secret` subtree or masked editor, only structure/semantics/focus changes advance `Tree::semantic_revision`.
- `a11y::root_private(&Tree)` causes the runner to send `set_private(surface)` once before the first commit.
- `a11y::snapshot(&Tree<Msg>) -> A11ySnapshot` / `a11y::encode(&Tree<Msg>) -> Vec<u8>` walks the laid-out tree: node 0 is synthetic `Window` (`a11y::WINDOW_NODE_ID`, empty label), layout containers are flattened, decorative leaves dropped, clickable containers aggregate descendant text. Enforces I7 limits and sets `truncated` when hit.

```rust
pub struct A11yNode {
    pub id: u64,                         // WidgetId or stable positional path hash
    pub role: Role,
    pub label: String,
    pub value: Option<String>,           // None for Secret
    pub selection: Option<TextSelection>,// editors: { anchor, caret } byte offsets into value; None for Secret
    pub rect: Rect,                      // surface-local logical px
    pub states: StateFlags,              // disabled, focused, selected, checked, expanded, secret, private, live
    pub actions: ActionFlags,            // activate, long_press, set_value, focus, scroll
    pub children: Vec<u32>,              // indices into nodes
}
pub struct A11ySnapshot { pub generation: u64, pub truncated: bool, pub nodes: Vec<A11yNode> }
```

Editors (`TextField`, `TextArea`, focused `SearchField`) export `TextSelection` within a ≤`MAX_STRING_BYTES` window around the caret (`editor::caret_window`, starting near a line start).

### Wire Codec and Sanitization

Little-endian binary v1 in `crystal-wayland/src/a11y.rs` (shared by `crystal-ui` and `crystal-comp`):

- **Header (20 B):** magic `CA11`, version `u16` (1), flags `u16` (bit 0 `truncated`, others rejected), generation `u64`, node count `u32`.
- **Node (44 B fixed + variable):** `id: u64`, `role: u8`, value marker `u8` (bit 0 value, bit 1 selection requiring value, others rejected), `actions: u16`, `states: u32`, `x: i32`, `y: i32`, `width: u32`, `height: u32`, `child_count: u32`, `label_len: u32`, `value_len: u32` (0 if no value); followed by `child_count` `u32` indices, UTF-8 label, UTF-8 value, and optional `anchor`/`caret` `u32`s on UTF-8 char boundaries.
- **Action wire codes:** `activate=1`, `long_press=2`, `set_value=3`, `focus=4`, `scroll_into_view=5` (0 invalid).
- **Bounds:** `MAX_SNAPSHOT_BYTES = 1 MiB`, `MAX_NODES = 8192`, `MAX_DEPTH = 64` (root = 1), `MAX_STRING_BYTES = 4096`, `MAX_CHILDREN = MAX_NODES - 1`.
- **Validation:** Iterative, non-panicking `decode` checks lengths before allocating and rejects bad UTF-8, unknown roles/bits, out-of-range/duplicate/root child indices, cycles, unreachable nodes, depth overflow, empty snapshots, misaligned selections, and trailing bytes. `encode` rejects anything `decode` would reject (`decode(encode(x)) == x`).
- **`sanitize(&mut snapshot, SanitizePolicy { drop_private })`:** Propagates `secret`/`private` to descendants; strips `value`/`selection`/`set_value` from secret nodes; with `drop_private`, replaces private nodes with a `"Private"` stub (keeping only `id`, `role`, `rect`, `private`/`secret` flags; dropping value, actions, subtree). Strips `is_spoofing_char`: `Cc`, `Cf` (`U+00AD`, `U+0600–U+0605`, `U+061C`, `U+06DD`, `U+070F`, `U+0890–U+0891`, `U+08E2`, `U+180E`, `U+200B–U+200F`, `U+202A–U+202E`, `U+2060–U+2064`, `U+2066–U+206F`, `U+FEFF`, `U+FFF9–U+FFFB`, supplementary `Cf`), tags (`U+E0000–U+E007F`), and variation selectors (`U+FE00–U+FE0F`, `U+E0100–U+E01EF`). Normalizes Tab/CR/LF/`U+2028`/`U+2029` to space (except `TextArea` values keep `\n`). Adjusts selection offsets (dropping if off-boundary), drops unreachable nodes, and re-indexes. `clean_line(text, max)` is also used by the broker for titles and `app_id`s.
- **Memfd transport:** `crystal_sys::shm::sealed_memfd` sets shrink/grow/write/seal; `shm::read_sealed` verifies all four seals, `size <= max`, and file length, then reads via positioned I/O.

### Actions

`a11y::perform_at(&Tree<Msg>, generation, node_id, action, value) -> Result<Option<Msg>, Refusal>` requires `tree.semantic_revision() == generation` (else `Stale`, preventing positional-id drift after rebuilds). `Activate` returns click `Msg`, `LongPress` returns long-press `Msg`, `SetValue` parses slider values (`0.25` or `25%`), `Focus` returns `Ok(None)` and the runner moves keyboard focus; `ScrollIntoView` is not offered yet. `Refusal`: `Unknown` (0 or >1 match), `Disabled`, `Unsupported`, `Secret` (`SetValue` in a secret subtree), `InvalidValue` (>4 KiB or unparseable; editors reject `SetValue`), `Stale`. App rules are consumer-kind-independent; the runner replies `performed(unknown)` for `Unknown`/bad action code and `refused` otherwise, and dispatches `Msg` through `update` without synthesizing input.

## Protocol (`protocols/crystal_a11y_v1.xml`)

64-bit ids and generations travel as `_lo`/`_hi` `uint` pairs; wire constants live in `crystal_wayland::a11y::wire`. Window ids are compositor-assigned and never reused.

### `crystal_a11y_provider_v1` (announced to all clients)

- Requests: `destroy`, `snapshot(serial, fd, size)` (missing seals = protocol error; decode failure = `invalid`), `changed(surface)` (≤1/commit, never for secret-only edits), `performed(serial, result)` (`ok|refused|unknown`), `set_private(surface)` (before first commit, irreversible).
- Events: `subscribe(surface, on)`, `snapshot_request(serial, surface)`, `perform(serial, surface, node_lo/hi, generation_lo/hi, action, value)`. Serials count per app.

### `crystal_a11y_consumer_v1` (consumer connections only)

- Requests:
  - `hello(kind)` (`screen_reader|agent`): must match spawned kind; any request before `hello`, duplicate `hello`, or mismatch is a protocol error.
  - `subscribe(window, on)` (window outside consumer's list → `window_removed`), `snapshot(serial, window)`, `perform(serial, window, node, generation, action, value)`.
- Events:
  - `window(window, app_id, title, trusted, focused)`, `window_removed(window)`, `focus(window)` (0 = none).
  - `snapshot(serial, fd, size)`: fresh compositor-encoded sealed memfd (never forwards app's fd).
  - `changed(window)`: ≤1 per 100 ms per window.
  - `result(serial, outcome)`: `ok`, `refused`, `denied`, `unknown`, `timeout`, `invalid`, or `busy` (also answers failed `snapshot`).
  - `denied(window, reason)`: `locked`, `disabled`, `policy`, or `private` when a visible window becomes blocked.
  - `command(command)`: screen reader only (intercepted Super+Alt keys).

## Compositor Broker (`crystal-comp`)

Implemented in `crates/crystal-comp/src/a11y.rs` (`A11yHub`) and wired in `inner.rs` (backend-independent).

### Supervision (I1, I2, I10)

- `main.rs` spawns `crystal-reader` (`accessibility.screen_reader`) and `crystal-agent` (`assistant.enabled`) from compiled-in `ConsumerKind::executable` resolved next to the compositor via `a11y::consumer_executable` (refuses non-absolute paths, enforces `root_owned_file`, skipped in `--deterministic`). User-writable installs (e.g. `~/.local/lib/crystal`) get no consumers; secure installs live under a root-owned path such as `/usr/lib/crystal`. `NotFound` or `PermissionDenied` logs once with no retry until re-enabled.
- Spawn uses a socketpair (client fd 3, `FD_CLOEXEC` cleared when already 3) and a cleared allowlisted env: `HOME`, `USER`, `LOGNAME`, `LANG`, `LANGUAGE`, `LC_*`, `TZ`, `XDG_*`, `DBUS_SESSION_BUS_ADDRESS`, `PATH=/usr/bin:/bin`, `CRYSTAL_A11Y_FD=3`, `CRYSTAL_A11Y_KIND`.
- Consumers call `crystal_sys::net::take_a11y_consumer()` first in `main`: validates env vars, dups fd 3 `CLOEXEC` (closing 3), and strips `CRYSTAL_A11Y_*` from children spawned via `crystal_sys::process`.
- `ConsumerSupervisor` reaps via `SessionChild` with 100 ms→8 s backoff. Turning a consumer off calls `close_a11y_consumers(kind)` (drops subscriptions/pending requests, disconnects, kills, reaps).

### Identity (I4)

- Window ids are assigned on first `commit_buffer` and dropped on unmap (`subscribe(surface, 0)`), `wl_surface.destroy`, or disconnect. Covers all client toplevels plus trusted shell/desktop surfaces (no popups/subsurfaces). `app_id` and `title` are `clean_line`-sanitized to ≤4096 B; `trusted=1` only for `SHELL_CLIENT`/`DESKTOP_CLIENT`.
- `crystal_app` is fixed at connection accept via `crystal_sys::net::peer_executable` (`SO_PEERPIDFD` + `/proc/self/fdinfo` + `process::launch_origin` + `pidfd_send_signal(0)` liveness check on Linux ≥6.5; false on older kernels). Must be a root-owned sibling in the compositor's root-owned directory (`a11y::is_crystal_executable`; trusted peers count). Note: `crystal_app` is a default-policy hint, not an A2 auth boundary (`exec` after connect with a forked child holding the socket can still match).

### State, Bounds, and Request Flow (I7)

- **No cached trees.** Per client: provider state, subscription counts, per-app serial counter, `set_private` set, per-surface `changed` timestamp, provider event queue, ≤256 expired serials. Per consumer: kind/hello, subscribed windows, coalesced event queue, and up to 8 latest-snapshot action tables (≤8192 entries; agent tables omit secret/private nodes and `focus`).
- **Pending bounds:** ≤16 pending requests per consumer, ≤4 per consumer+app (`busy` when full), 2 s deadline (`timeout`). Every cancellation path removes unsent `snapshot_request`/`perform` from the app's queue.
- **Snapshots:** Read (`read_sealed`), decoded, sanitized (`drop_private` + strip `focus` and secret `focused` for agent), and re-encoded into a new sealed memfd on the app's thread without holding the hub lock. Unsealed (`unsealed`) or oversized (`too_large`) answers send `invalid` to the consumer and disconnect the app; decode failure sends `invalid` only. A snapshot with a private root or all-private top level permanently marks the window private.
- **Perform:** Rejected (`refused`) unless generation matches the latest delivered snapshot's table, or `denied` if the node/action is absent from the table; forwarded with generation to the app.
- **Changes:** Only the first `changed(surface)` per commit counts; up to 8 extras are ignored, >8 triggers protocol error `flood`. Forwarded ≤1 per 100 ms (`CHANGE_INTERVAL`) per window with a single trailing deadline when held.

### Policy (I6) and Lock Screen

Checked on every `subscribe`, `snapshot`, `perform`, window-list update, and reply. Hidden windows are omitted from the window list and answer `unknown` (no `denied` oracle); visible windows that become blocked emit `denied(reason)`.

| Condition | Screen Reader | Agent |
|---|---|---|
| Locked, blanked, or inactive VT | `denied(locked)`; lock screen only while locked on active output | `denied(locked)` |
| Consumer off | `denied(disabled)` | `denied(disabled)` |
| Trusted shell/desktop surface | Read & act | Hidden |
| `app_allowed` false or sensitive Crystal app not in `allow_apps` | Read & act | Hidden (`policy`) |
| `act = false` | — | `perform` → `denied`, reading unaffected |
| Private root or `set_private` | Read | Hidden (`private`) |
| Secret node | Read without value, no `set_value` | Read without value/focus state, no action |
| Any node | All offered actions | No `focus` |

- **Gate:** `InnerServer::set_a11y_gate(locked, output_active)` runs every main-loop pass (before any buffered-work `continue`) and immediately on lock. Closing it ends subscriptions (`denied(locked)`), tells apps `subscribe(surface, 0)`, cancels pending requests, answers queued snapshots `denied`, drops queued `changed`, and clears action tables. `set_a11y_policy` applies live with the same purge for newly blocked windows/actions.
- **Lock screen:** `LockScreen::a11y_tree` exposes heading `"Locked: <user>"`, time, secret focused password `TextField` (no value/selection), live status line, media state, and info lines with fixed ids. Served to screen readers while locked on an active output as one trusted read-only window (`crystal-lock`, `"Lock screen"`, fresh id per lock; all `perform` → `denied`). Super+Ctrl+Enter and Super+Alt reader keys bypass `LockKeys`.

### Reading Indicator (I8) and Energy

- `crystal_shell_v1.a11y_reading(active, kinds)` (opcode 10; bit 0 screen reader, bit 1 agent) goes only to the shell. Active while subscribed/pending, for 5 s (`READING_LATCH`) after the last activity, and for the agent whenever connected with the gate open. Drawn in the taskbar (universal-access figure / eye in `accent`; see [design.md](design.md)).
- Deadlines are armed only when needed: consumer thread (pending request), app thread (held `changed`), shell thread (reading latch), main loop (consumer restart backoff). With no consumer, idle `voluntary_ctxt_switches` does not grow.

## Screen Reader (`crates/crystal-reader`)

Spawned when `accessibility.screen_reader` is enabled (Refract › Accessibility or Super+Ctrl+Enter). Calls `take_a11y_consumer()`, binds `crystal_a11y_consumer_v1` via registry + `sync`, sends `hello(screen_reader)`, and speaks `"Screen reader on"`.

- **Energy & memory:** Single poll on compositor fd, speech fd, and config watcher (no timer). At most 1 snapshot in flight for the active window; tracks ≤256 live regions, ≤32 queued utterances, ≤32 KiB say-all buffer.
- **Focus & live speech:** `focus` subscribes/snapshots the new window and unsubscribes the previous one. First snapshot speaks window title + app name (last dotted segment; trusted lock screen speaks `"Lock screen"` only) and focused node. Subsequent snapshots interrupt speech on focus move or announce label/state/value/edit/caret/selection changes on the focused node (secret nodes carry no value/selection so typing is silent). `live` and `Alert` nodes queue text changes after focus speech (never on first snapshot).
- **Node description:** Label (or subtree text if unlabelled), role (omitted for label/cell/list item/custom), `"protected"` for secrets or value (`"blank"` for empty editor), state words (`on`/`off`, `checked`, `expanded`/`collapsed`, `selected`, `unavailable`), and list item count.
- **Editors:** Diffs edits around common prefix/suffix; `reader_echo` controls character/word/both/none echo (pastes >1 char always spoken; deletions say `"deleted"` unless echo is off). Selection growth/shrink says text + `"selected"`/`"unselected"` (>200 B: char count); collapse says `"unselected"`. Caret moves speak line (or `"blank"`), single char (named space/punctuation, `"end of line"`), or word at caret.
- **Commands:** When `A11yHub::reader_listening` is true, the compositor intercepts Super+Alt bindings and delivers `command` (≤32 queued). Review cursor walks pre-order actionable/text/control items, tracks focus, and carries snapshot generation on actions (`"Not available"` on refused, `"Not responding"` on timeout/busy).

| Super+Alt + | Command | Super+Alt + | Command |
|---|---|---|---|
| Right / Left | Next / previous item | Space | Focus item |
| Home / End | First / last item | H / Shift+H | Next / previous heading |
| Up | Repeat item | W | Where am I (window + focused item) |
| Down | Say all from item | Page Down / Up | Read next / previous window (no focus move) |
| Enter | Activate item (or focus) | Escape | Stop speech |

- **Speech (`crystal_sys::speech`):** Connects to speech-dispatcher SSIP under `XDG_RUNTIME_DIR` (never `SPEECHD_ADDRESS`), client `user:crystal-reader:main`, priority `message`, pipelined `SPEAK`, `CANCEL SELF` on interrupt, single-line text with leading `.` doubled. Spawns `speech-dispatcher --spawn` once if missing; falls back to `espeak-ng` per utterance (text on stdin, locale voice, killed/reaped on interrupt); stays silent and retries dispatcher on each utterance if neither exists.
- **Settings (live via config watcher):** `reader_rate` (`Slowest=-60`, `Slow=-30`, `Normal=0`, `Fast=40`, `Fastest=80` / espeak-ng WPM), `reader_voice` (`FEMALE1`/`MALE1` / `+f3`/`+m3`, `Default` reconnects), `reader_echo`.

## Later Stages

1. **AT-SPI2 bridge for third-party apps:** Apps export to a private bus reachable only by Crystal's bridge, which translates them into `crystal_a11y_v1` nodes for `crystal-reader`. No other AT client is allowed.
2. **App intents:** Declared high-level verbs exposed by apps.
3. **Agent consumer:** Model over loopback by default, action journal with undo, and shell-drawn confirmations (I9).
4. **System context index.**
