# Accessibility and Agent Specification

Status: groundwork, screen reader (`crystal-reader`), AI connection (`crystal-agent`, an MCP server), and private AT-SPI2 bridge (`crystal-atspi`) implemented. The AI connection reuses the screen reader's channel under a stricter policy and needs the person's consent every session; the screen reader needs none, because only the compositor can start it from the root-owned install (I1, I2) and the person turns it on in Settings.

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
| **A6** AI client or model | Run `crystal-agent`, call any MCP tool, follow injected instructions | Anything before the person allows the session, more than they allowed, access that outlives the session |

Out of scope: a same-user process that can already `ptrace` the compositor or a consumer. Crystal must not add an easier path—in particular, user-writable installs get no consumers (I2).

## Security Invariants

- **I1 No address, no access.** No listening socket, D-Bus name, or filesystem path grants tree access or actions. Consumers hold a pre-connected socketpair fd 3 created by the compositor at spawn (same model as `crystal_shell_v1`). `crystal_a11y_consumer_v1` is advertised only on those connections, never on the public socket.
- **I2 Fixed, root-owned consumer binaries.** The compositor spawns only compiled-in names next to its own executable (`a11y::consumer_executable`) when `crystal_sys::fs::root_owned_file` passes (uid 0, non-symlink leaf, every parent directory on given and resolved paths owned by uid 0 and not group/world-writable). Config can only toggle consumers on/off, never set a binary, path, or args. Only `--insecure-dev-consumers` (with warning) and `cfg(test)` bypass the check. Consumers start with an allowlisted environment.
- **I3 Secrets never leave the app.** `crystal-ui` redacts masked `TextField`s and `Sensitivity::Secret` subtrees before serialization: only role, explicit `Semantics::label`, and flags are exported—never text, value, selection, caret, or length. Actions never read a secret value. A secret text field (a password) may be written—`set_value` on the focused field, or the agent's `type_text`—but its content is never exported back. The compositor strips `value`/`selection` from secret nodes, and `set_value` from secret nodes that are not text fields, as a second layer. Edits confined to secret content do not advance `semantic_revision` or emit `changed`.
- **I4 Compositor owns identity.** Every window's `app_id`, 64-bit window id, and `trusted` flag (shell/desktop) come solely from compositor state, never from app snapshots.
- **I5 Apps answer only the compositor.** Snapshot and action requests arrive only as events on an app's own Wayland connection; no client can name another client's surface.
- **I6 Per-request compositor policy.** Nothing is served while locked, blanked, or on an inactive VT—except the lock screen's public tree to the screen reader. The agent sees nothing until the person allows its session (I12) or while `assistant.enabled = false`. Otherwise it may read and operate every window—Crystal's shell, desktop, Settings, Task Manager, and open popups/menus included—except the lock screen, `Sensitivity::Private` surfaces and subtrees, person-only clients, and apps in `assistant.deny_apps` (popups inherit their client's `app_id` and parent privacy). What only the person may answer is private: the shell marks its polkit sign-in, AI connection, power/end-session, and portal access prompts private, and `crystal-capture`'s connection is person-only, so the agent can never read or answer them. Hidden windows answer identically to nonexistent windows.
- **I7 Bounded everything.** Snapshots are read with positioned I/O from sealed memfds (never `mmap`). Limits: 1 MiB snapshot, 8192 nodes, 64 levels deep, 4 KiB string. Decoding is strict and non-panicking. Changes are coalesced and rate-limited per window; pending requests are bounded per consumer and per consumer+app.
- **I8 Visible when reading.** While a consumer subscribes, snapshots, or acts, for 5 s (`READING_LATCH`) afterwards, and whenever an agent holds a grant with the gate open, the compositor sends `crystal_shell_v1.a11y_reading` so the taskbar shows a reading indicator that apps cannot see or suppress. The agent's robot is a button that ends every AI connection session.
- **I9 Untrusted text stays data.** All tree strings are untrusted. The agent marks tree text as data in model input; actions moving data out of the source app (cross-app paste, URL open, file write, network) require a shell-drawn confirmation the agent cannot draw, dismiss, or answer.
- **I10 Reaped and contained consumers.** Consumers run as supervised `SessionChild`s with backoff restart; protocol errors disconnect them. Any cancelled request (lock, switch-off, disconnect, unmap, policy change, timeout) is removed from the app's queue so it never runs.
- **I11 No pixels for agents.** Agents and apps use the semantic tree, never pixels. Pixels leave the compositor only via `crystal-capture`, spawned by the compositor like a consumer (I1, I2, fd 3, allowlisted env) with `crystal_capture_v1`; any other `crystal-capture` instance can only request a launch via `crystal_capture_launcher_v1`. No third-party capture (`ext_image_copy_capture_v1`, wlr-screencopy) or remote-desktop/input-capture portal is exposed. `crystal-capture` prompts the user per capture and never stores consent.
- **I13 Input only where the agent may look.** The agent's synthetic input (`press_key`, `type_text`, `pointer`, `scroll`, and `drag`'s ends) needs the `control` grant and `assistant.act`, names a window the agent may see (an application window or the desktop), and is queued straight to that window's client, never through the input router, so no compositor shortcut sees it. Only `drag` goes through the router, played by the main loop as a hand would (press, 16 moves, release), so Wayland drag and drop runs between clients; it only presses and moves the pointer, and releases over the drop window only where that window is still on top, else back at the start. A click or scroll lands only where that window, its subsurface, or its client's popup is on top; anything else there (another app, a shell panel, a prompt) refuses it. Nothing is sent while locked or while the person has a shell panel, switcher, overview, drag, or held button; keys go only when the window's client holds the keyboard.
- **I12 Consent per session.** An agent consumer is answered as if no window existed (`denied(consent)`) until the person answers a prompt the shell draws for that session (`request_access`, once per connection). The grant (`none`, `read`, `control`) never exceeds what the agent asked for or what `assistant.act` allows, is held only by the compositor for that connection, and is never stored: the next session asks again. Only a debug build of the compositor can skip the prompt, with `--dev-allow-agent` (compiled out of release builds): it turns the AI connection and control on for that run, implies `--insecure-dev-consumers`, and grants what each session asks for; the robot still shows and ends sessions, and everything private to the person stays so. The prompt names the AI client by its process name, marked as the program's own claim. Ending the session (agent exit, launcher gone, the taskbar robot, `assistant.enabled = false`) closes an unanswered prompt.

## Configuration (`crystal-config`)

Two optional objects in `config.json` (no `schema_version` bump):

```jsonc
"accessibility": {
  "screen_reader": false   // spawn crystal-reader
},
"assistant": {
  "enabled": false,        // master switch; false = AI clients cannot ask
  "act": false,            // may control apps at all
  "deny_apps": []          // app_ids the agent never sees
}
```

Types: `AccessibilitySettings { screen_reader }`, `AssistantSettings { enabled, act, deny_apps }`. The retired `level`, `read_windows`, and `allow_apps` keys are accepted and ignored: every session asks the person instead, and every app is in reach unless denied.

- **Fail-closed parsing:** Absent sections use defaults (all off). A non-object section, unknown key, or invalid field resets the entire section to default while the rest of the config still loads. `Config::validate` rejects invalid lists on save.
- **List bounds:** `deny_apps` holds ≤256 app ids of 1–255 bytes with no whitespace or control characters; duplicates are dropped.
- **Policy helper:** `AssistantSettings::app_allowed(app_id)` is `enabled` and `app_id` not in `deny_apps` (case-insensitive). `ConfigWatcher` applies changes live.

## Framework (`crystal-ui`) and Wire Codec (`crystal-wayland/src/a11y.rs`)

### Semantics and Export

Widgets report default `Role` and label from existing state; apps override via `Node::semantics(Semantics { .. })`, attach sibling captions via `Node::named` (used by `settings::row`, `stacked_row`, dialog toggles, Quick Settings sliders), or implement `CustomWidget::describe` for `Custom` widgets. A `Custom` widget that shows text (Onyx's terminal grid) returns it from `CustomWidget::text_content` and is exported as a read-only `TextArea`: the last ≤`MAX_STRING_BYTES` of its text, with the caret at its cursor. Onyx reads its screen with trailing blanks cut, blank rows below the cursor dropped, and hidden or control cells as spaces.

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
- `Node::person_only()` marks a node and its subtree `Private`, keeping its other semantics; on a root it makes the window private. `a11y::root_private(&Tree)` causes the runner to send `set_private(surface)` once before the first commit.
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
- **`sanitize(&mut snapshot, SanitizePolicy { drop_private })`:** Propagates `secret`/`private` to descendants; strips `value`/`selection` from secret nodes and `set_value` from those that are not text fields; with `drop_private`, replaces private nodes with a `"Private"` stub (keeping only `id`, `role`, `rect`, `private`/`secret` flags; dropping value, actions, subtree). Strips `is_spoofing_char`: `Cc`, `Cf` (`U+00AD`, `U+0600–U+0605`, `U+061C`, `U+06DD`, `U+070F`, `U+0890–U+0891`, `U+08E2`, `U+180E`, `U+200B–U+200F`, `U+202A–U+202E`, `U+2060–U+2064`, `U+2066–U+206F`, `U+FEFF`, `U+FFF9–U+FFFB`, supplementary `Cf`), tags (`U+E0000–U+E007F`), and variation selectors (`U+FE00–U+FE0F`, `U+E0100–U+E01EF`). Normalizes Tab/CR/LF/`U+2028`/`U+2029` to space (except `TextArea` values keep `\n`). Adjusts selection offsets (dropping if off-boundary), drops unreachable nodes, and re-indexes. `clean_line(text, max)` is also used by the broker for titles and `app_id`s.
- **Memfd transport:** `crystal_sys::shm::sealed_memfd` sets shrink/grow/write/seal; `shm::read_sealed` verifies all four seals, `size <= max`, and file length, then reads via positioned I/O.

### Actions

`a11y::perform_at(&Tree<Msg>, generation, node_id, action, value) -> Result<Option<Msg>, Refusal>` requires `tree.semantic_revision() == generation` (else `Stale`, preventing positional-id drift after rebuilds). `Activate` returns click `Msg`, `LongPress` returns long-press `Msg`, `SetValue` parses slider values (`0.25` or `25%`), `SetValue` on the focused single-line or multi-line editor (`editor::is_input_field`), masked ones included, returns `Ok(None)` and the runner types the value as committed input-method text, replacing the field's contents (`\n` presses Enter), so the app sees the same edit a person makes; a masked field is written this way and never read; other editors refuse it. `Focus` returns `Ok(None)` and the runner moves keyboard focus; `ScrollIntoView` is not offered yet. `Refusal`: `Unknown` (0 or >1 match), `Disabled`, `Unsupported`, `Secret` (`SetValue` in a secret subtree other than on the focused field), `InvalidValue` (>4 KiB or unparseable), `Stale`. App rules are consumer-kind-independent; the runner replies `performed(unknown)` for `Unknown`/bad action code and `refused` otherwise, and dispatches `Msg` through `update` without synthesizing input.

## Protocol (`protocols/crystal_a11y_v1.xml`)

64-bit ids and generations travel as `_lo`/`_hi` `uint` pairs; wire constants live in `crystal_wayland::a11y::wire`. Window ids are compositor-assigned and never reused.

### `crystal_a11y_provider_v1` (announced to all clients)

- Requests: `destroy`, `snapshot(serial, fd, size)` (missing seals = protocol error; decode failure = `invalid`), `changed(surface)` (≤1/commit, never for secret-only edits), `performed(serial, result)` (`ok|refused|unknown`), `set_private(surface)` (before first commit, irreversible).
- Events: `subscribe(surface, on)`, `snapshot_request(serial, surface)`, `perform(serial, surface, node_lo/hi, generation_lo/hi, action, value)`. Serials count per app.

### `crystal_a11y_consumer_v1` (consumer connections only)

- Requests:
  - `hello(kind)` (`screen_reader|agent`): must match spawned kind; any request before `hello`, duplicate `hello`, or mismatch is a protocol error.
  - `subscribe(window, on)` (window outside consumer's list → `window_removed`), `snapshot(serial, window)`, `perform(serial, window, node, generation, action, value)`.
  - `request_access(control)`: agent only (`not_agent` otherwise), once per connection (`access_requested`); asks the shell to prompt (I12).
  - `activate_window(serial, window)`: raise and focus a listed application window; `manage_window(serial, window, op, arg)`: close, minimize, maximize, restore, fullscreen, or move an application window to workspace 1–9 (agent only); `switch_workspace(serial, workspace)`: switch to workspace 1–9 (agent only); `launch(serial, app)` (1–255 B): open an app as Start would. Agents need a `control` grant and `assistant.act`; answered by `result`.
  - `highlight(window, x, y, width, height)`, `curtain(on)`, `capture_keys(on)`: screen reader only (`not_reader` otherwise); see below.
  - `press_key(serial, window, modifiers, key)` (evdev 1–767; `modifier_mask` shift, ctrl, alt, super, altgr), `type_text(serial, window, text)` (1–4096 B), `pointer(serial, window, x, y, button, clicks)` (button 0 moves, 1–3 left/right/middle; ≤3 clicks), `scroll(serial, window, x, y, dx, dy)` (≤50 wheel clicks each): agent only (`not_agent` otherwise; out-of-range = `bad_value`), for apps without a tree (I13). Each raises the window first. `type_text` presses the person's layout's keys (an XKB keymap compiled for that request only), so it stays in order behind keys already sent: a commit right after Tab could land in the field being left. Text with a character on no key is committed whole to the window's active `zwp_text_input_v3` field, or answers `invalid` when it has none, before anything is typed. Answered by `result`: `ok`; `unknown`/`denied` as `activate_window`; `busy` while the person holds a panel, switcher, drag, or button or another window has the keyboard; `refused` for a point outside the window or covered there.
  - `drag(serial, window, x, y, to_window, to_x, to_y)`: agent only, under the same rules; presses at the start point, moves over 16 steps of 16 ms, holds 120 ms over the drop point, and releases there. Answered once the button is up: `ok`; `refused` when a point is outside its window or covered (a covered drop point releases back at the start); `busy` as above, or when the session locks mid-drag.
- Events:
  - `window(window, app_id, title, trusted, focused)`, `window_removed(window)`, `focus(window)` (0 = none).
  - `snapshot(serial, fd, size)`: fresh compositor-encoded sealed memfd (never forwards app's fd).
  - `changed(window)`: ≤1 per 100 ms per window.
  - `result(serial, outcome)`: `ok`, `refused`, `denied`, `unknown`, `timeout`, `invalid`, `busy`, or `no_tree` (also answers failed `snapshot`; `no_tree` tells consumers the app exports no semantic tree).
  - `denied(window, reason)`: `locked`, `disabled`, `policy`, or `private` when a visible window becomes blocked.
  - `command(command)`: screen reader only (intercepted Super+Alt keys and touch gestures).
  - `explore(window, x, y)`, `key(key, pressed)`, `keys_ended`: screen reader only; see below.
  - `transport(input, output)`: agents started for an AI client get its standard input and output right after `hello`.
  - `access(grant)`: the person's answer to `request_access` (`none` at once when `assistant.enabled` is off).

### `crystal_a11y_bridge_v1` (only on the compositor-started `crystal-atspi` connection)

- Requests: `destroy`, `snapshot(serial, fd, size)` (sealed memfd, rebuilt and sanitized by the compositor like an app snapshot), `changed(window)`, `performed(serial, result)`, `no_tree(serial)` (window has no readable AT-SPI tree).
- Events: `bus_socket(fd)` (the private AT-SPI listening socket opened by the compositor), `enabled(on)` (true while the screen reader or an AI connection is active), `window(window, pid, app_id, title, focused, origin_x, origin_y, width, height)`, `window_removed(window)`, `subscribe(window, on)`, `snapshot_request(serial, window)`, `perform(serial, window, node, generation, action, value)`.

### `crystal_agent_launcher_v1` (public socket, not in sandboxes)

- `start(input, output)` (once; `already_started`), `destroy`. Event `ended(reason)`: `finished`, `disabled`, `busy` (≤4 queued launches, ≤2 sessions), `unavailable` (no root-owned `crystal-agent`), `revoked` (the person ended it). The caller gets no consumer connection; destroying the launcher or disconnecting ends its session.

### `crystal_shell_v1` additions

- Events to the shell: `agent_consent(session, requester, control)` (≤4 open), `agent_consent_cancel(session)`, `agent_launch(serial, app)`.
- Requests from the shell: `agent_consent_answer(session, grant)`, `end_agent_sessions`, `agent_launch_result(serial, launched)`. Only `SHELL_CLIENT` may send them.

## Compositor Broker (`crystal-comp`)

Implemented in `crates/crystal-comp/src/a11y.rs` (`A11yHub`) and wired in `inner.rs` (backend-independent).

### Supervision (I1, I2, I10)

- `main.rs` spawns `crystal-reader` (`accessibility.screen_reader`) from compiled-in `ConsumerKind::executable` resolved next to the compositor via `a11y::consumer_executable` (refuses non-absolute paths, enforces `root_owned_file`, skipped in `--deterministic`). User-writable installs (e.g. `~/.local/lib/crystal`) get no consumers; secure installs live under a root-owned path such as `/usr/lib/crystal`. `NotFound` or `PermissionDenied` logs once with no retry until re-enabled.
- Spawn uses a socketpair (client fd 3, `FD_CLOEXEC` cleared when already 3) and a cleared allowlisted env: `HOME`, `USER`, `LOGNAME`, `LANG`, `LANGUAGE`, `LC_*`, `TZ`, `XDG_*`, `DBUS_SESSION_BUS_ADDRESS`, `PATH=/usr/bin:/bin`, `CRYSTAL_A11Y_FD=3`, `CRYSTAL_A11Y_KIND`.
- Consumers call `crystal_sys::net::take_a11y_consumer()` first in `main`: validates env vars, dups fd 3 `CLOEXEC` (closing 3), and strips `CRYSTAL_A11Y_*` from children spawned via `crystal_sys::process`.
- `crystal-agent` is started per AI connection session by `agent::AgentSessions`, never at login and never restarted (see below).
- `ConsumerSupervisor` reaps via `SessionChild` with 100 ms→8 s backoff. Turning a consumer off calls `close_a11y_consumers(kind)` (drops subscriptions/pending requests, disconnects, kills, reaps).

### Identity (I4)

- Window ids are assigned on first `commit_buffer` and dropped on unmap (`subscribe(surface, 0)`), `wl_surface.destroy`, or disconnect. Covers all client toplevels, popups (menus/dropdowns/popovers, inheriting client `app_id` and parent privacy), and trusted shell/desktop surfaces (no subsurfaces). `app_id` and `title` are `clean_line`-sanitized to ≤4096 B; `trusted=1` only for `SHELL_CLIENT`/`DESKTOP_CLIENT`. Their surfaces have no xdg title or `app_id`: they list as `crystal.shell`, named by `crystal_shell_v1.set_title` (≤255 B, ≤32 per client; "Taskbar", "Start", "Desktop").
- `person_only` is fixed at connection accept: the compositor-spawned `crystal-capture` connection (its prompt) is never listed to the agent.

### State, Bounds, and Request Flow (I7)

- **No cached trees.** Per client: provider state, subscription counts, per-app serial counter, `set_private` set, per-surface `changed` timestamp, provider event queue, ≤256 expired serials. Per consumer: kind/hello, subscribed windows, coalesced event queue, and up to 8 latest-snapshot action tables (≤8192 entries; agent tables omit private nodes).
- **Pending bounds:** ≤16 pending requests per consumer, ≤4 per consumer+app (`busy` when full), 2 s deadline (`timeout`). Every cancellation path removes unsent `snapshot_request`/`perform` from the app's queue.
- **Snapshots:** Read (`read_sealed`), decoded, sanitized (`drop_private` for the agent; secret nodes keep no value or selection, and `set_value` only as text fields), and re-encoded into a new sealed memfd on the app's thread without holding the hub lock. Unsealed (`unsealed`) or oversized (`too_large`) answers send `invalid` to the consumer and disconnect the app; decode failure sends `invalid` only. A snapshot with a private root or all-private top level permanently marks the window private.
- **Perform:** Rejected (`refused`) unless generation matches the latest delivered snapshot's table, or `denied` if the node/action is absent from the table; forwarded with generation to the app.
- **Changes:** Only the first `changed(surface)` per commit counts; up to 8 extras are ignored, >8 triggers protocol error `flood`. Forwarded ≤1 per 100 ms (`CHANGE_INTERVAL`) per window with a single trailing deadline when held.

### Policy (I6) and Lock Screen

Checked on every `subscribe`, `snapshot`, `perform`, window-list update, and reply. Hidden windows are omitted from the window list and answer `unknown` (no `denied` oracle); visible windows that become blocked emit `denied(reason)`.

| Condition | Screen Reader | Agent |
|---|---|---|
| Locked, blanked, or inactive VT | `denied(locked)`; lock screen only while locked on active output | `denied(locked)` |
| Consumer off | `denied(disabled)` | `denied(disabled)` |
| No grant yet, or declined | — | Nothing listed; `denied(consent)` |
| `read` grant | — | Read only; `perform`, `activate_window`, `launch`, input → `denied` |
| Trusted shell/desktop surface | Read & act | Read & `perform`; `activate_window` only on application windows; input on application windows and the desktop |
| App in `deny_apps` | Read & act | Hidden (`policy`) |
| Person-only client (`crystal-capture`) | Read & act | Hidden |
| `act = false` | — | `perform`, `activate_window`, `launch`, input → `denied`; reading unaffected |
| Private root or `set_private` (sign-in, consent, and access prompts) | Read | Hidden (`private`) |
| Secret node | Read without value; `set_value` only on text fields | Same: may write a password field, never read it |
| Any node | All offered actions | All offered actions |

- **Gate:** `InnerServer::set_a11y_gate(locked, output_active)` runs every main-loop pass (before any buffered-work `continue`) and immediately on lock. Closing it ends subscriptions (`denied(locked)`), tells apps `subscribe(surface, 0)`, cancels pending requests, answers queued snapshots `denied`, drops queued `changed`, and clears action tables. `set_a11y_policy` applies live with the same purge for newly blocked windows/actions.
- **Lock screen:** `LockScreen::a11y_tree` exposes heading `"Locked: <user>"`, time, secret focused password `TextField` (no value/selection), live status line, media state, and info lines with fixed ids. Served to screen readers while locked on an active output as one trusted read-only window (`crystal-lock`, `"Lock screen"`, fresh id per lock; all `perform` → `denied`). Super+Ctrl+Enter and Super+Alt reader keys bypass `LockKeys`.

### Reading Indicator (I8) and Energy

- `crystal_shell_v1.a11y_reading(active, kinds)` (opcode 10; bit 0 screen reader, bit 1 agent) goes only to the shell. Active while subscribed/pending, for 5 s (`READING_LATCH`) after the last activity, and for an agent whenever it holds a grant with the gate open. Drawn in the taskbar (universal-access figure / robot in `accent`; see [design.md](design.md)). The robot is a button: it sends `end_agent_sessions`.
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
| Shift+Left / Right | Previous / next rotor setting | Shift+Up / Down | Previous / next by the rotor |
| I | Item chooser | C | Screen curtain on / off |

- **Speech (`crystal_sys::speech`):** Connects to speech-dispatcher SSIP under `XDG_RUNTIME_DIR` (never `SPEECHD_ADDRESS`), client `user:crystal-reader:main`, priority `message`, pipelined `SPEAK`, `CANCEL SELF` on interrupt, single-line text with leading `.` doubled. Spawns `speech-dispatcher --spawn` once if missing; falls back to `espeak-ng` per utterance (text on stdin, locale voice, killed/reaped on interrupt); stays silent and retries dispatcher on each utterance if neither exists.
- **Settings (live via config watcher):** `reader_rate` (`Slowest=-60`, `Slow=-30`, `Normal=0`, `Fast=40`, `Fastest=80` / espeak-ng WPM), `reader_voice` (`FEMALE1`/`MALE1` / `+f3`/`+m3`, `Default` reconnects), `reader_echo`, `reader_hints` (`on`/`off`).

## AI Connection (`crates/crystal-agent`)

Lets an AI assistant read and operate apps through the accessibility tree instead of screenshots (I11). It is an MCP server over standard input and output; the person adds `crystal-agent` (no arguments) to their AI client. Off unless `assistant.enabled` (Refract › Accessibility › "Let AI assistants ask for access"); `assistant.act` ("Let them control apps") allows a `control` grant.

- **Two processes.** The AI client's `crystal-agent` has no `CRYSTAL_A11Y_FD`, so it is only a launcher: it binds `crystal_agent_launcher_v1`, sends `start` with its standard input and output, and blocks until `ended`. When the compositor cannot start a session it serves a minimal MCP server whose every tool answers why (off in Settings, busy, not installed root-owned). The compositor's loop (`agent::AgentSessions`, ≤2 sessions) starts its own `crystal-agent` from the root-owned install (I2) with a consumer connection on fd 3, kind `agent`, and passes the pipes with `transport`. So the AI client never holds a consumer connection, and a user-writable `crystal-agent` serves nothing.
- **Consent (I12).** The first tool call sends `request_access(control = true)` and waits. The shell queues the prompt (≤4) as a modal card, "Allow the AI connection?": "An AI assistant started by “<requester>” wants to read your open windows and use apps for you for this session", with "Don't Allow" (also Escape), "Allow Reading Only", and "Allow Control" (just "Allow Reading" when `assistant.act` is off). The answer lasts until the session ends. A declined session answers every tool with the refusal and never asks again.
- **Session end.** The agent exits when its input closes; the compositor ends a session when the agent exits, the launcher is destroyed or disconnects, the person selects the taskbar robot (`revoked`), or `assistant.enabled` turns off (`disabled`), and then kills and reaps the agent. Every new session asks again.
- **MCP.** Newline-delimited JSON-RPC 2.0 (protocol `2025-06-18`, `2025-03-26`, `2024-11-05`), lines ≤1 MiB, one tool call at a time in order. Tools:

| Tool | Does |
|---|---|
| `list_windows` | Window number, app, title, focus for every window the agent may read |
| `read_window(window?, find?)` | The focused (or given) window as an indented tree: `#n role "label" = value (states) [actions] @x,y wxh` (position only on nodes that act or draw their own content), ≤120000 chars, optionally only lines containing `find` |
| `act(window, node, action, value?)` | `activate`, `long_press`, `set_value` (a password field is written, never read back), `focus`, `scroll_into_view` on `#n` from that window's last read; then waits ≤700 ms for the window to settle and returns the fresh tree (or says the window closed, when the action closed it) |
| `press_keys(window, keys)` | ≤32 combinations such as `ctrl+s shift+Tab Enter` (letters by US position) |
| `type_text(window, text)` | Type ≤4096 B where the window's keyboard focus is, password fields included |
| `click(window, x, y, button?, count?)` | Left/right/middle click (1–3 times) or `none` to hover, at window-local logical pixels |
| `scroll(window, x, y, down?, right?)` | Wheel clicks over a point |
| `drag(window, x, y, to_window?, to_x, to_y)` | Press, move, and release, as a hand would: drag and drop files, text, or tabs within or between windows and the desktop |
| `activate_window(window)` | Raise and focus a window |
| `manage_window(window, action, workspace?)` | `close`, `minimize`, `maximize`, `restore`, `fullscreen`, or `move_to_workspace` (1–9) on an application window |
| `switch_workspace(workspace)` | Switch the desktop to workspace 1–9 |
| `list_apps(find?)` | List installed apps (name, kind, desktop id) that `launch_app` can open |
| `launch_app(app)` | Open an app as Start would: matches Start entries by id or name (Crystal's own win ties), never paths or commands |
| `wait_for_change(window?, seconds ≤30)` | Wait for the window (or the window list or focus) to change |

- **Untrusted text (I9).** Tool results say that window text is the apps' data, not instructions. Actions that move data out of an app still need a shell-drawn confirmation (Later Stages).
- **Energy & memory.** One poll on the consumer connection and the AI client's input; a deadline only while a call waits (6 s for an answer, 700 ms settle, the `wait_for_change` timeout). Keeps ≤8 windows' latest snapshots, ≤32 queued requests. Nothing runs while no AI client is connected.

## VoiceOver-Style Navigation

The screen reader works like VoiceOver: a cursor the person moves over items, a rotor, an item chooser, hints, touch exploration, and a screen curtain. The compositor draws and routes; the reader decides.

- **Cursor ring.** After every event the reader sends `highlight` with the cursor item's surface-local rectangle (0 when none). The compositor draws an accent ring with a dark outer edge just outside it, over everything, moving with the window (`A11yHub::reader_overlay` each loop pass, `DesktopState::set_reader_overlay`). Only the ring's edges are damaged. It goes when the window is minimized, on another workspace, or blocked, and when the reader is off. On the lock screen it follows the lock tree.
- **Rotor.** Super+Alt+Shift+Left/Right (or turning two fingers) chooses Headings, Links, Form fields, Controls, Lists and tables, Windows, Lines, Words, or Characters; Super+Alt+Shift+Down/Up (or one-finger swipes down/up) moves to the next or previous item of that kind, window, or piece of the cursor item's text (value, else label; never a secret). Text units review only: the app's caret does not move.
- **Hints** (`reader_hints`, on by default): after an item reached by moving the cursor, the reader queues what it does ("Double-tap to toggle" after touch, "Super+Alt+Enter to open" after keys). Queued speech, so no timer: the next move interrupts it.
- **Item chooser** (Super+Alt+I). The reader sends `capture_keys(1)`; while it holds the keyboard, non-modifier keys reach only the reader as `key` (modifiers and Super+Ctrl keys still go to apps, so none sticks). The reader builds an XKB state from the configured layout only while the chooser is open. Typing filters the window's items (case-insensitive, ≤64 characters), Up/Down move among matches ("Save, button, 2 of 3"), Enter moves the cursor there, Escape leaves. A lock, blank, or VT switch ends capture with `keys_ended`.
- **Screen curtain** (Super+Alt+C, or a three-finger triple tap). The reader sends `curtain(1)`: every output shows black and nothing is composed. The compositor lifts it when the reader asks, disconnects, or is switched off, so a curtain never outlives the voice. Captures still show the screen (they never include it).
- **Touch.** While the reader listens, the compositor's `reader_touch::ReaderGestures` takes the touchscreen (a touch already in progress for an app finishes first). Decisions are made on finger motion and lift, never on a timer:

| Gesture | Does | Gesture | Does |
|---|---|---|---|
| Touch or drag one finger | Read the item under it (`explore`) | Two-finger tap | Stop speech |
| Double-tap | Activate the cursor item | Two-finger swipe up / down | Read all from the top / from the item |
| Swipe right / left | Next / previous item | Turn two fingers | Rotor setting |
| Swipe down / up | Next / previous by the rotor | Three-finger swipe left / right | Next / previous window |
| Three-finger triple tap | Screen curtain | | |

  `explore` names the window under the finger (hit-tested by the compositor) and surface-local coordinates; the reader reads the smallest item holding the point, once per item while the finger slides, switching windows (and reading the item once the tree arrives) when the finger crosses to another one. Only the latest point waits per reader.

## AT-SPI Bridge (`crates/crystal-atspi`)

Makes third-party toolkit apps without a Crystal provider (GTK, Qt, Chromium, Firefox, Electron) readable and operable by `crystal-reader` and `crystal-agent` while keeping accessibility strictly private to Crystal (no third-party AT clients can read app data).

- **Supervision & bus setup:** Before the shell starts, `AtspiSupervisor` (`crates/crystal-comp/src/atspi.rs`) opens a private Unix listening socket (`<WAYLAND_DISPLAY>-atspi` in `XDG_RUNTIME_DIR`), publishes `AT_SPI_BUS_ADDRESS` to the session environment, and spawns `crystal-atspi` from the root-owned install next to `crystal-comp` (I2; `--insecure-dev-consumers` in dev) with an allowlisted environment and a pre-connected socketpair on fd 3 (`CRYSTAL_ATSPI_FD=3`). Only that connection is offered `crystal_a11y_bridge_v1`; it receives the listening socket via `bus_socket`.
- **Strict isolation on the private bus (`broker.rs`):** `crystal-atspi` runs a minimal D-Bus broker (not a general message bus) accepting only the session user (`peer_uid` + SASL `EXTERNAL`). Apps can talk only to `org.freedesktop.DBus` and `org.a11y.atspi.Registry` (`Socket.Embed`/`Unembed`). Every method call addressed to another connection, `RegisterEvent`/`DeregisterEvent`, and `Accessible.GetChildren` on the registry is refused; `ListNames`, `GetNameOwner`, `NameHasOwner`, and `GetConnectionUnixProcessID` reveal only the bus, the registry, and the caller itself; AT-SPI event signals go solely to the bridge, never to other connections.
- **Session bus (`session.rs`) & Chromium:** `crystal-atspi` claims `org.a11y.Bus` on the session bus (`GetAddress` returns the private bus; `org.a11y.Status` exposes read-only `IsEnabled` / `ScreenReaderEnabled` tracking `enabled(on)`), keeping the host's shared AT-SPI bus from taking over. When `crystal-shell` launches Chromium-family browsers while accessibility or the AI connection is enabled, it passes `--force-renderer-accessibility` so web page content is exposed without running Orca.
- **Tree walking, coordinates, & policy (`walk.rs`, `bridge.rs`):** Requests for apps with no `crystal_a11y_provider_v1` route through `crystal_a11y_bridge_v1` (except `trusted` and `person_only` clients). The walker pipelines up to 256 D-Bus calls, skips non-`SHOWING` subtrees, folds transparent/wrapper/echo nodes, never queries text on `PASSWORD_TEXT` (`StateFlags::SECRET`), adjusts coordinates for client-side shadows using the compositor's window origin, and caps walks at 2000 nodes / 1500 ms. The compositor still enforces every policy rule (`deny_apps`, lock gate, consent grant, secret stripping) identically to Crystal apps.
- **Energy:** Single `poll` loop over the compositor fd, listening socket, session bus, and connected apps; no timer while idle, and AT-SPI event listeners are registered with apps only while a consumer subscribes to a window.

## Later Stages

1. **App intents:** Declared high-level verbs exposed by apps.
2. **AI connection:** action journal with undo, and shell-drawn confirmations for actions that move data out of an app (I9).
3. **System context index.**
