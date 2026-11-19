# Crystal Desktop

Crystal is a Linux Wayland desktop written in Rust and designed for laptops
first: energy efficiency is the top design priority, followed by low memory
use (see `CLAUDE.md` for the rules). It is software rendered and deliberately
does not use libwayland, wlroots, Smithay, a GUI toolkit, or an async runtime.

**Status:** Crystal 0.1 is a development build, not a release.
GPL-3.0-or-later, Linux x86_64, Rust 1.97.1 stable, Edition 2024.

This development build runs as a real session directly on DRM/KMS and evdev from a
text-console login, or nested in a host Wayland compositor (Hyprland) for
development. A deterministic headless renderer serves the unit tests. All
three outputs share one compositor core that never branches on the backend.

The desktop includes the compositor and inner Wayland server, floating window
management, three workspaces, clipboard and drag-and-drop, a supervised
out-of-process shell, notifications and tray state, plus Onyx, Lattice, and
Refract.

## Design: Crystal Glass

The target design is settled. The code below still shows the earlier
layout (top bar, dock, three workspaces), so this build is mid-migration.

- **Frosted glass everywhere.** Shell surfaces and app windows are
  translucent glass with a specular rim. Text sits on denser reading layers
  or in "bubbles". The terminal keeps a lighter, see-through glass.
- **Fully adaptive, no light or dark mode.** Crystal measures the
  wallpaper's brightness once, when it changes. Bright wallpapers get clear
  glass and dark text, dark ones get smoked glass and light text, and
  cards and text shade themselves from the measured backdrop.
- **Windows 11 shapes, Hyprland behavior.** A floating taskbar with
  centered apps and a Start menu, rounded corners, and window controls on
  the right. Tiling (Hyprland dwindle) and floating (Windows) windows switch
  with one control, workspaces 1–9, and Hyprland's default keys.
- **iOS notifications.** One banner at the top centre waits on a single
  timer, then moves into a notification centre that slides down from the
  top.
- **Phones too.** Below 640 logical px: one full-screen app at a time, a
  home bar, a card switcher, an iOS-style Settings, a Files drawer, and
  long-press action sheets. No workspaces and no floating windows.
- **Apps:** Onyx (terminal), Lattice (files, with Windows 11-style groups
  and full context menus), Refract (21 settings pages, laid out like macOS
  System Settings), and Beryl (notes). Icons are simple Font Awesome Free
  glyphs.
- **Budget:** at most 128 MB for Crystal itself on one 1080p screen, growing
  with screen pixels, and zero wakeups when idle. Multiple screens arrive in
  v3.

Try it: open `web-demo/index.html` in a browser. The bar above the desktop
picks the screen size (phone to 4K), layout, glass, motion, and wallpaper
brightness, and can show every repaint. URL options open specific states,
for example `?res=phone&page=wifi` or `?wall=midnight&ws=2`.

Read more in `plan/`:

| Document | Covers |
|---|---|
| `ui_design_spec.md` | Look, adaptive colors, glass, icons, taskbar, windows, notifications, phone layout, context menus, efficiency budget |
| `settings_design_spec.md` | Refract: layout and all 21 pages |
| `lattice_design_spec.md` | Lattice: groups, menus, clipboard, drawer, desktop mode |
| `tray_widgets_design_spec.md` | Quick Settings |
| `onyx_design_spec.md` | Onyx |
| `crystal_ui_framework.md` | `crystal-ui`, the from-scratch app framework |
| `build_prompts.md` | Step-by-step prompts that build the design, framework first |

Crystal borrows no UI code. The framework, layout, text editing, icon
rendering, and menus are written in this workspace as the apps need them.
The third-party allowlist (`png`, `ttf-parser`, `serde_json`) stays closed.

## Build and launch

```sh
cargo build --release --workspace
crystal-comp                       # drm from a VT, nested under Wayland
crystal-comp --backend drm         # direct session (video + input groups)
crystal-comp --backend nested      # development window
```

Install `crystal-comp`, `crystal-shell`, `crystal-onyx`, `crystal-lattice`, and
`crystal-refract` in one directory. The compositor starts its siblings from
there.

The host display is captured before Crystal creates its separate inner
display, so shell and app children cannot connect to the outer compositor by
mistake. The last non-fixed nested size is stored under
`$XDG_STATE_HOME/crystal/nested-size` (or `~/.local/state/crystal/nested-size`).

Useful switches:

```text
--backend auto|nested|drm|headless
--drm-device PATH
--idle-blank SECONDS               (DRM; default 300, 0 disables)
--fixed-size WIDTHxHEIGHT
--debug-overlay
--damage-overlay
--trace-wayland=outer|inner|all
--no-blur
--no-animations
--capture FILE.ppm --exit-after-capture
```

Trace output contains protocol metadata only. It never logs clipboard
payloads, client pixels, or notification contents. PPM capture writes
Crystal's internal virtual output, not a screenshot of the host desktop.

### Verification

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p crystal-acceptance -- --audit-lock
cargo run -p crystal-acceptance -- --no-build --golden-dir DIR [--update]
```

## Energy model

Every Crystal process sleeps in `poll` until real work arrives. No loop
polls on a timer. An idle nested session measured 8 compositor wakeups and
0 shell wakeups in 10 seconds, with no measurable CPU time. Before the
event-loop rework the same session had about 12,700 wakeups and used roughly
10% of a core.

- The inner server runs one blocking thread per client. Each thread waits on
  its socket and an eventfd waker. Shared-state changes wake only the threads
  they concern, plus the compositor.
- The compositor renders only damaged rectangles, through a clipped canvas.
  It renders only after the previous frame completed: the host frame
  callback in nested mode, the page flip in DRM mode. Client frame callbacks
  fire only after Crystal presents, so a static screen stops every client
  from drawing.
- The shell samples battery, network, volume, and the clock once a minute,
  aligned to the clock. It commits a new panel only when something visible
  changed.
- Onyx polls its PTYs directly instead of running reader threads. It redraws
  at most once per compositor frame.
- In DRM mode the display powers down after `--idle-blank SECONDS` (default
  300, `0` disables). Nothing is rendered while the display is blanked or
  another VT is active.

## Direct session (DRM/KMS)

Log in on a text console and run:

```sh
crystal-comp            # auto: drm without WAYLAND_DISPLAY, nested with it
crystal-comp --backend drm [--drm-device /dev/dri/card1] [--idle-blank 600]
```

The user needs access to `/dev/dri/card*` (the `video` group or a logind seat
ACL) and `/dev/input/event*` (the `input` group). No root, seatd, or logind
API is used.

- Crystal prefers the built-in laptop panel (eDP, LVDS, or DSI), drives its
  preferred mode, and double-buffers XRGB8888 dumb buffers. Only damaged rows
  are copied into scan-out memory, and page flips are event driven.
- Input comes straight from evdev, with hotplug through inotify on
  `/dev/input`. Keyboards and mice are supported. Touchpads get gently
  accelerated motion, two-finger scrolling, tap-to-click (one finger left,
  two right, three middle), clickfinger buttons on clickpads, and
  disable-while-typing.
- Clients receive a built-in US XKB keymap. Crystal tracks modifier state
  itself.
- `Ctrl+Alt+F1..F12` switches VTs. A VT switch releases DRM master and input
  and sends key releases, so no key sticks. Exiting, `SIGTERM`, `SIGINT`, or
  `SIGHUP` restores the console's CRTC, text mode, and keyboard mode.

## Rendering and the nested backend

The shared renderer includes clipped premultiplied source-over composition,
rounded fills and borders, linear gradients, soft shadows, bilinear ARGB image
scaling, damage tracking, and cached downsampled separable blur. These are used
by compositor-owned window shadows, rounded glass borders, and the shell panel,
not merely exposed as dormant primitives.

```sh
cargo test --workspace
cargo run -p crystal-comp -- --backend headless --size 1280x720 --capture crystal.ppm
cargo run -p crystal-comp -- --backend nested --size 1280x720
cargo run -p crystal-acceptance -- --audit-lock
```

The nested backend double-buffers its outer `wl_shm` surface and copies only
damage into it.

Nested debugging currently supports host pointer/keyboard forwarding, preserved
XKB keymap FDs, a software cursor, `F11` fullscreen, `F12`/`--debug-overlay`
diagnostics with FPS, frame time, damage, surface/focus/workspace, buffer age,
and inner protocol-error counters,
frame-paced PPM capture, `--damage-overlay`, `--fixed-size WIDTHxHEIGHT`, and
role-aware outer and inner wire tracing through
`--trace-wayland=outer|inner|all`. Trace records include direction, client,
object, interface, opcode, byte count, and FD count without payload contents.
`--no-blur` disables the
glass pass for comparisons and profiling.
When Hyprland advertises `zwp_keyboard_shortcuts_inhibit_manager_v1`,
`Ctrl+Alt+G` toggles shortcut capture for the nested surface; losing keyboard
focus always releases it. If inhibition is unavailable, physical Right Alt is
translated to Crystal Super so workspace and window shortcuts remain usable.
`Super+T` launches Onyx, `Super+R` toggles the launcher, `Super+Q` closes the
focused window, and `Super+1..3` changes workspace.

Each nested session also creates a distinct
`$XDG_RUNTIME_DIR/crystal-wayland-$PID` inner socket. The current inner server
implements isolated display/registry handshakes and bounded `wl_compositor` / 
`wl_shm` surfaces; committed buffers are copied into compositor-owned memory
and displayed as nested desktop layers.

## Inner Wayland server

Stable `xdg_wm_base`, `xdg_surface`, `xdg_toplevel`, `xdg_positioner`, and
`xdg_popup` roles are available. Popups use validated positioners, configure/ack
state, parent-relative placement, reposition notifications, and undecorated
popup layers. The server enforces role uniqueness and configure
acknowledgements, propagates titles into window snapshots, and releases frame
callbacks only after the corresponding Crystal output presentation.

The compatibility layer also advertises `wl_subcompositor`,
`zxdg_decoration_manager_v1`, and `wp_viewporter`. Subsurfaces enforce role and
parent ownership and are composed relative to their parent; decoration requests
negotiate Crystal's server-side mode; viewport source/destination state is
validated and retained per surface.

`wl_data_device_manager` provides clipboard sources, MIME offers, selection
replacement/cancellation, and cross-client transfers. Transfer descriptors are
forwarded directly to the selection owner through SCM_RIGHTS, so Crystal never
reads or logs clipboard payloads. Drag-and-drop validates the compositor-issued
pointer-grab serial, enforces one-shot sources and drag-icon roles, routes
enter/motion/leave/drop by surface ownership, negotiates MIME types and
copy/move/ask actions, forwards transfer FDs directly, and reports cancellation,
physical drop, and completion to the source. Version 1/2 data-device clients use
the legacy accept/drop lifecycle while version 3 clients use explicit actions
and `finish`.

The inner server advertises a virtual `wl_output` and `wl_seat`. It passes the
host-provided XKB keymap FD unchanged, reports keyboard repeat settings, hit
tests nested pointer coordinates, assigns click focus, and routes pointer,
wheel, key, modifier, and focus events only to the owning inner client. Host
resize acknowledgements update every already-bound `wl_output`; maximized and
fullscreen XDG clients receive a fresh configure serial and dimensions, while
floating clients retain their compositor-managed geometry.

## Window management (current build)

Floating management currently provides server decorations, raise-on-click,
titlebar dragging with geometry preservation, edge and corner resizing with
bounded XDG configure/acknowledgement state, minimize, maximize/fullscreen
configure state, `Super+Q` close, and three isolated workspaces selected with
physical `Super+1..3` keycodes. The compositor also exposes a shell-facing
window inventory and typed activate, minimize, maximize, fullscreen, close, and
move-to-workspace actions; this is the integration boundary for the separate
`crystal-shell` process.

## Shell (current build)

`crystal-shell` is spawned as a separate supervised process. Its private
`crystal_shell_v1` global is advertised only over an inherited Unix socket pair,
never on the public inner Wayland socket. It receives complete window,
workspace, and focus snapshots and can issue typed window actions. Unexpected
shell exits are restarted with bounded exponential backoff without ending the
desktop session or its application clients. Build the workspace before a direct
debug launch so `target/debug/crystal-shell` is available beside the compositor.

The trusted protocol also assigns wallpaper, panel, and overlay roles to shell
`wl_surface` objects. The shell commits a configured PNG wallpaper with
aspect-cover scaling, falling back to its resize-aware gradient when the file
is missing or invalid, plus a 48px bottom panel through bounded `wl_shm` buffers, including
workspace indicators and window slots. The panel refreshes its local clock,
battery capacity, live default-sink volume/mute state through Crystal's bounded
in-tree PulseAudio native-protocol client, and network state;
when wpa_supplicant's control socket is accessible it reads `STATUS` directly
and shows the connected SSID. Missing or inaccessible optional services render
explicit unavailable labels. Hovering the audio label and scrolling adjusts
volume in 5% steps (bounded to 0–150%); primary click toggles mute. Role-aware composition keeps wallpaper below
application windows, suppresses application decorations on shell layers, and
places panel/overlay content above them.

The panel is a premultiplied translucent ARGB surface over a cached glass pass.
Crystal downsamples the underlying region, runs separable blur passes, and
reuses the result until the pixels, geometry, or configured radius changes.
The schema-version-1 `blur` value reloads live in the compositor; a value of
zero bypasses the pass.

`Super+R` toggles a modal full-screen launcher surface and `Escape` closes it.
While mapped, the compositor prevents pointer and keyboard events from leaking
to application windows beneath it. The launcher resizes with the nested output,
redraws from shell state, and is genuinely unmapped with
`wl_surface.attach(NULL)` when closed. `--open-launcher` opens it at startup for
deterministic debugging and screenshot capture.

Launcher mapping and dismissal use a reversible 180ms cubic ease-out fade with
premultiplied alpha. The schema-version-1 `animations` setting applies live;
`--no-animations` is a session-wide hard override and is preserved when the
supervisor restarts the shell.

Launcher entries are discovered from the XDG application data directories with
desktop-ID override precedence. Hidden and non-application entries are omitted;
`Exec` quoting and field codes are parsed without invoking a command shell.
PNG `Icon` entries are resolved from XDG icon themes and pixmaps, decoded into
premultiplied ARGB, cached, and aspect-contained in launcher and desktop tiles.
SVG, JPEG, and animated image decoding remain outside V1.
Physical typing filters entries case-insensitively, arrow keys move the paged
selection, and `Enter` launches the selected command with Crystal's inner
`WAYLAND_DISPLAY` inherited by the child.

Discovered applications are also exposed on a dedicated premultiplied-ARGB
desktop surface between the wallpaper and application layers. Its adaptive grid
respects the panel reservation, blends shadows and labels over the wallpaper,
and receives normal `wl_pointer` events from the compositor. Single click
updates shell-owned selection state; a second click on the same icon within
500ms launches it.

Notifications use a dedicated bounded ARGB shell role placed at the top-right,
so they receive pointer input only inside their visible geometry. Up to four
cards stack with transparent spacing, progress accents, and per-card click
dismissal; removing the last card genuinely unmaps the surface. Repeat
`--notification SUMMARY` to inject deterministic notification stacks while
debugging or capturing golden frames.

The shell includes an in-tree D-Bus client/server wire implementation with
EXTERNAL authentication, bounded little-endian framing, `Hello`, and
`RequestName`. When the standard name is free it serves
`org.freedesktop.Notifications` methods for `Notify`, `CloseNotification`,
`GetCapabilities`, and `GetServerInformation`, emits `NotificationClosed`, and
feeds live calls into the rendered stack. In a nested host session it never
replaces an existing notification daemon; ownership conflicts are reported as
an explicit unavailable state. `--wait-for-notification` delays frame capture
until a live notification has mapped.

## Configuration

Shared schema-version-1 configuration lives at
`$XDG_CONFIG_HOME/crystal/config.json`. It covers theme, accent, wallpaper,
blur, animations, and `us`/`gb` keyboard layout. Writes use a same-directory
temporary file, fsync, atomic rename, and parent-directory fsync. The shell
watches atomic replacements through inotify, applies theme changes live, keeps
the last valid configuration after malformed edits, and displays a visible
configuration-error notification. `crystal-refract` currently provides the
command-line configuration editor, for example
`crystal-refract --theme light --accent '#00d4ff' --blur 12 --wallpaper ~/Pictures/desktop.png`.
The Refract GUI implements Display, Network, Personalization, Privacy, and
About. It edits every supported schema-v1 setting, refreshes read-only
wpa_supplicant/link state without storing credentials, states the enforced
telemetry/capture/remote-access/clipboard boundaries, and reports bounded
kernel, CPU, memory, version, and license details.

## Apps (current build)

`crystal-ui` is the shared application framework. Its `client` module is the
application-side Wayland foundation (its `dbus` module carries session-bus
support for the shell). The client discovers and binds Crystal globals,
creates configured XDG toplevels, forwards pointer and keyboard events,
paces redraws with frame callbacks, and commits bounded XRGB SHM buffers. Its
retained canvas supplies clipped primitives and uses the shared in-tree
outline rasterizer: `ttf-parser` loads TTF/OTF outlines, while Crystal performs
curve flattening, non-zero-winding scan conversion, 4×4 antialiasing, legacy
kern-table adjustment, premultiplied blending, and glyph caching.
`CRYSTAL_FONT` can select a font; known system fonts are discovered in a
stable order, with the compact bitmap alphabet retained only as a fallback.

The toolkit also publishes and requests UTF-8 clipboard selections through
`wl_data_device_manager`, transfers payloads over nonblocking pipes with a 4 MiB
consumer limit, and creates independently configured native `xdg_popup`
surfaces. Popup pointer events retain their owning popup identity so application
menus cannot be confused with their parent surface.

Launching `crystal-refract` inside a Crystal session now opens the actual
retained settings GUI. Its Display, Network, Personalization, Privacy, and About
pages render as a normal XDG client; theme, blur, animation, and keyboard-layout
controls write through the same atomic configuration store. Command-line flags
remain available for scripted debugging and configuration tests.

Onyx is now a real PTY-backed XDG terminal. It opens the configured shell on a
new Linux pseudoterminal, propagates window resizes through `TIOCSWINSZ`, maps
physical keys and modifiers, preserves bounded scrollback, assembles UTF-8, and
handles the core CSI cursor, erase, SGR color, and alternate-screen sequences.
Pointer dragging selects terminal cells; `Ctrl+Shift+C` and `Ctrl+Shift+V` use
the shared Wayland clipboard, while `Ctrl+Shift+F` opens incremental search with
match highlighting.
Each tab owns an independent PTY, terminal state, and scrollback. `Ctrl+Shift+T`
creates a tab, `Ctrl+Shift+W` closes one, `Ctrl+Tab` cycles, and clicking the tab
strip activates it. `--tabs 1..8` seeds deterministic multi-tab captures.
`crystal-onyx --command COMMAND` provides deterministic terminal sessions for
debugging and capture.

Lattice now renders the real filesystem with folders-first sorting, list/grid
views, selection and double-click navigation, hidden-file toggling, multiple
location tabs, parent navigation, keyboard traversal, new-folder creation, and
bounded scrolling. Delete uses Freedesktop Trash layout with collision-safe
names, percent-encoded source paths, ISO deletion timestamps, and rollback if
the `.trashinfo` commit fails. `Ctrl+C` publishes the selected absolute path and
`Ctrl+V` recursively copies clipboard paths with collision-safe destination
names; `Ctrl+X` followed by `Ctrl+V` moves them, using an atomic rename when
possible and a guarded copy/delete fallback across filesystems. F2 or the
context menu opens an in-window rename editor with conflict and path validation.
Activating a regular file launches the configured default opener directly,
without a command shell. Right click opens a genuine XDG context menu for open,
copy-path, rename, and trash actions. Pointer lasso selection works in both list and grid layouts, and
copy/trash operate on the full multi-selection. `--open-context-menu` and
`--open-lasso` expose those states at startup for golden captures.

## Acceptance tests

Nested acceptance runs can launch an application and terminate automatically:

```sh
crystal-comp --backend nested --debug-app target/debug/crystal-lattice \
  --capture lattice.ppm --capture-delay-ms 2500 --exit-after-capture
```

Repeat `--debug-app-arg ARG` to pass deterministic arguments to the launched
client. Capture waits until an application surface is mapped, eliminating the
startup race from visual tests.

`crystal-acceptance` runs twenty deterministic nested cases at 800×450 and
1280×720. They cover the desktop, launcher, notifications, debug overlay,
desktop menu, tray popups, light theme, blur-disabled rendering, Refract,
Lattice, and Onyx. Its `--deterministic` compositor mode freezes
machine-dependent shell data and ignores host input while capturing Crystal's
internal framebuffer. It never captures the host desktop. Goldens are not
committed. Record them from a reviewed build, then compare against them:

```sh
cargo build --workspace
cargo run -p crystal-acceptance -- --no-build --update --golden-dir /tmp/crystal-goldens
cargo run -p crystal-acceptance -- --no-build --golden-dir /tmp/crystal-goldens
```

Use `--case NAME` to select cases. The runner finds the workspace binaries
beside its own executable, wherever the target directory is configured.
`crystal-acceptance --audit-lock` enforces the exact third-party
package/version allowlist used by CI.

## OS boundary

All host OS access goes through `crates/crystal-sys`: descriptors, Unix
sockets with SCM_RIGHTS/credential passing, memfd SHM, pipes, PTYs, inotify,
and local time. The Linux implementation lives in `src/linux/`; `src/luna/` is
a signature-identical LunaOS stub, and `crates/crystal-sys/PORTING.md` maps
each API to the LunaOS native ABI and lists the remaining LunaOS gaps.
`cargo test -p crystal-acceptance --test portability` fails if any other crate
uses platform `std::os` modules, `extern` blocks, or inline assembly.

## Delivery plan

Done (each step has a first implementation):

1. OS boundary crate (`crystal-sys`, Linux backend plus LunaOS stub),
   protocol XML generator, headless backend, and deterministic renderer
   tests.
2. Outer Wayland client and blank, resizable nested `xdg_toplevel`.
3. Nested input, frame pacing, debug overlay, and frame capture.
4. Inner Wayland server and bounded SHM clients.
5. XDG windows, decorations, focus, resize, workspaces, clipboard, and
   popups.
6. Private shell protocol and separate `crystal-shell`.
7. Onyx, Lattice, and Refract.
8. Notifications and tray integrations.
9. Direct DRM/KMS and evdev backend.
10. VT recovery, performance, licensing, packaging, and release validation.

Next: the Crystal Glass design migration, in the order of
`plan/build_prompts.md`:

11. Renderer primitives: anti-aliased paths, Font Awesome icon masks, and
    text runs.
12. Adaptive look: wallpaper luminance, derived tokens, `crystal_theme_v1`,
    and `crystal_glass_v1`.
13. `crystal-ui`, the from-scratch app framework
    (`plan/crystal_ui_framework.md`).
14. Window manager: tiling/floating switch, workspaces 1–9, Hyprland keys,
    and window glass.
15. Shell: taskbar, Start, Quick Settings, and iOS-style notifications.
16. Phone layout: status strip, home bar, and switcher.
17. Apps on `crystal-ui`: Onyx, then menus and overlays, Lattice, Refract,
    and Beryl.
18. Acceptance: idle, memory ceiling, goldens, and text contrast.

## Scope and compatibility

- Nested and DRM outputs must look identical at equal virtual sizes. The
  compositor core never branches on the backend.
- Runtime dependencies are the standard library plus `png`, `ttf-parser`,
  and `serde_json` (with the latter's required dependencies). Crystal uses no
  libwayland, Wayland crates, wlroots, Smithay, libc/nix, graphics or input
  libraries, GUI toolkits, async runtimes, or runtime protocol generation.
- External clients must use `wl_shm`. XWayland, GPU rendering, dma-buf,
  touch and tablet input, fractional scaling, screen capture, and remote
  desktop are out of scope. DRM drives one display and prefers the built-in
  panel. Multiple screens arrive in v3.
- The direct session ships a built-in US keymap. Other layouts are not yet
  available on DRM. Nested sessions use the host keymap.

## Licence

GPL-3.0-or-later.
