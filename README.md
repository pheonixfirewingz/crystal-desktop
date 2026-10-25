# Crystal Desktop

Crystal is a Linux-only Wayland desktop written in Rust. Its V1 development
release runs the complete desktop in a nested Hyprland window, with a
deterministic headless renderer for unit tests. It is software rendered and
deliberately does not use libwayland, wlroots, Smithay, a GUI toolkit, or an
async runtime. Direct DRM/VT operation is the next hardware milestone and is
not represented as complete by this nested release.

The nested V1 includes the compositor and inner Wayland server, floating window
management, three workspaces, clipboard and drag-and-drop, a supervised
out-of-process shell, notifications and tray state, plus Onyx, Lattice, and
Refract. Its outer `xdg_toplevel` uses triple-buffered damage-only `wl_shm`
copies paced by host frame callbacks.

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

Floating management currently provides server decorations, raise-on-click,
titlebar dragging with geometry preservation, edge and corner resizing with
bounded XDG configure/acknowledgement state, minimize, maximize/fullscreen
configure state, `Super+Q` close, and three isolated workspaces selected with
physical `Super+1..3` keycodes. The compositor also exposes a shell-facing
window inventory and typed activate, minimize, maximize, fullscreen, close, and
move-to-workspace actions; this is the integration boundary for the separate
`crystal-shell` process.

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

`crystal-client` is the shared application-side Wayland foundation. It discovers
and binds Crystal globals, creates configured XDG toplevels, forwards pointer
and keyboard events, paces redraws with frame callbacks, and commits bounded
XRGB SHM buffers. Its retained canvas supplies clipped primitives and uses the
shared in-tree outline rasterizer: `ttf-parser` loads TTF/OTF outlines, while
Crystal performs curve flattening, non-zero-winding scan conversion, 4×4
antialiasing, legacy kern-table adjustment, premultiplied blending, and glyph
caching. `CRYSTAL_FONT` can select a font; known system fonts are discovered in
a stable order, with the compact bitmap alphabet retained only as a fallback.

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

Nested acceptance runs can launch an application and terminate automatically:

```sh
crystal-comp --backend nested --debug-app target/debug/crystal-lattice \
  --capture lattice.ppm --capture-delay-ms 2500 --exit-after-capture
```

Repeat `--debug-app-arg ARG` to pass deterministic arguments to the launched
client. Capture waits until an application surface is mapped, eliminating the
startup race from visual tests.

`crystal-acceptance` runs twelve fixed 800×450 nested cases covering the
desktop, launcher, notifications, debug overlay, desktop menu, tray popup,
light theme and light launcher, blur-disabled rendering, Refract, Lattice
context menu, and Onyx tabs. Its
`--deterministic` compositor mode freezes machine-dependent shell data and
ignores host input while capturing Crystal's internal framebuffer. It never
captures the host desktop. Verify the committed byte-exact PPM goldens with:

```sh
cargo build --workspace
target/debug/crystal-acceptance --no-build
```

Use `--case NAME` to select cases and `--update` only after visually reviewing
an intentional rendering change. `crystal-acceptance --audit-lock` enforces the
exact third-party package/version allowlist used by CI; license details are in
`THIRD_PARTY.md`.

All host OS access goes through `crates/crystal-sys`: descriptors, Unix
sockets with SCM_RIGHTS/credential passing, memfd SHM, pipes, PTYs, inotify,
and local time. The Linux implementation lives in `src/linux/`; `src/luna/` is
a signature-identical LunaOS stub, and `crates/crystal-sys/PORTING.md` maps
each API to the LunaOS native ABI and lists the remaining LunaOS gaps.
`cargo test -p crystal-acceptance --test portability` fails if any other crate
uses platform `std::os` modules, `extern` blocks, or inline assembly.

See [CRYSTAL_DESKTOP_PLAN.md](CRYSTAL_DESKTOP_PLAN.md) for scope and delivery
order. Licensed under GPL-3.0-or-later.
