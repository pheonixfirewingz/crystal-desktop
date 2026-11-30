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

The target design is settled. The window manager, taskbar, Start, and Quick
Settings follow it; notifications, the phone layout, menus, and the apps are
still being migrated (`plan/build_prompts.md`).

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
  and full context menus), Refract (22 settings pages, laid out like macOS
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
| `settings_design_spec.md` | Refract: layout and all 22 pages |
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
--backend auto|nested|drm|headless|offscreen
--renderer auto|vulkan|software    (DRM; offscreen is always Vulkan)
--drm-device PATH
--idle-blank SECONDS               (DRM; default 300, 0 disables)
--fixed-size WIDTHxHEIGHT
--debug-overlay
--damage-overlay
--frame-stats                      (per-frame damage and timings on stderr)
--trace-wayland=outer|inner|all
--no-blur
--no-animations
--capture FILE.ppm --exit-after-capture
--open start|quick-settings|centre (open a shell panel at startup)
--open-desktop-menu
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
- Clients receive a full XKB keymap compiled via runtime-loaded `libxkbcommon`
  (`crystal_sys::xkb`), supporting all international layouts, variants, dead
  keys, Compose sequences, AltGr, and per-window layout switching (`Super+Space`).
  itself.
- `Ctrl+Alt+F1..F12` switches VTs. A VT switch releases DRM master and input
  and sends key releases, so no key sticks. Exiting, `SIGTERM`, `SIGINT`, or
  `SIGHUP` restores the console's CRTC, gamma table, text mode, and keyboard
  mode.

### Color, Night Light, and HDR

Refract › Displays sets these; the compositor applies them live.

- **Night light** warms the white point (5500 K at warmth 0 to 2000 K at
  100) from sunset to sunrise, on custom hours, or always (Manual). Sunset
  and sunrise come from the time zone's coordinates in
  `/usr/share/zoneinfo/zone1970.tab`; there is no location service. It is
  programmed into the CRTC gamma table, so it costs nothing per frame, and
  the compositor sleeps until the next schedule change.
- **Color profile** loads an ICC v2/v4 display profile from
  `~/.local/share/icc`, `/usr/share/color/icc`, or `/var/lib/colord/icc`.
  Its `vcgt` calibration goes into the gamma table under Night Light. Its
  primaries describe the display to color-managed clients. SDR content is
  not gamut-mapped through the profile.
- **HDR** (Vulkan renderer, a display whose EDID accepts SMPTE ST 2084)
  switches the connector to BT.2100 PQ with 10 bits per channel
  (`HDR_OUTPUT_METADATA`, `Colorspace`, `max bpc`). Frames compose into a
  half-float buffer, so SDR content blends exactly as on an SDR display. The
  damaged part is then encoded as PQ, with SDR white at the chosen luminance
  (203 cd/m² by default), into 10-bit scan-out images. HDR costs one
  half-float frame of memory (16 MB at 1080p, 66 MB at 4K) while it is on.
  Direct scan-out of client buffers is off in HDR. Another VT gets an SDR
  signal and the console's gamma back.
- `wp_color_management_v1` gives clients the output's description (sRGB, or
  PQ/BT.2020 with the display's gamut and luminance) and accepts parametric
  surface descriptions: sRGB, gamma 2.2, BT.1886, linear, and PQ transfer,
  with sRGB, BT.2020, or Display P3 primaries. The GPU renderer converts
  described surfaces into the composition space and compresses HDR
  highlights into the output's headroom (tone mapping). Client dma-bufs may
  be 10-bit (`AR30`/`XR30`/`AB30`/`XB30`). The software renderer offers only
  sRGB and gamma 2.2. ICC-based surface descriptions are not offered.

```sh
crystal-refract --night-light on --night-light-schedule custom \
    --night-light-from 21:00 --night-light-to 07:00 --night-light-warmth 60
crystal-refract --hdr on --color-profile ~/.local/share/icc/display.icc
```

### Login session (dogfooding)

```sh
session/install.sh                  # release build into ~/.local/lib/crystal
session/install.sh --system         # also register wayland-sessions, portal, power udev rules,
                                    # Refract's Polkit helper, and the unlock PAM services (sudo)
session/debug_install.sh            # debug build with session logging (accepts the same flags)
```

The login manager (greetd, or Crystal's own below) starts
`~/.local/bin/crystal-session`, which runs the DRM
backend and logs to `~/.local/state/crystal/session.log` (the previous run is
kept as `session.log.old`). Log out from Start › Power to return to the
greeter. Re-run `session/install.sh` after changes and log in again.

On a CPU with x86-64-v3 (AVX2, FMA, BMI2; Intel Haswell, AMD Excavator and
later) `install.sh` builds for it into `target/x86-64-v3`. Software
rendering frames take about a third less time and the pixels are identical.
The level is saved as `~/.local/lib/crystal/cpu-level`, and
`crystal-session` refuses to start that install on a CPU without these
instructions. `CRYSTAL_CPU_LEVEL=baseline session/install.sh` builds for any
x86-64 CPU.

### Login manager (crystal-greeter)

`crystal-greeter` replaces greetd. It is a small root daemon
(`crystal-greeter.service`, aliased to `display-manager.service`) that shows
the login screen as an unprivileged system user (`crystal-greeter`, in a
logind greeter session) running `crystal-comp --kiosk crystal-greeter --ui`
on VT 1. It checks passwords through PAM (service `crystal-greeter`, with
expired-password changes and any other prompts PAM asks), opens the session
through `pam_systemd`, and starts the chosen `wayland-sessions` entry
through the person's login shell. It remembers the last person and each
person's session in `/var/lib/crystal-greeter/state`.

- **Switching users:** Start › Power › Switch user locks the session and
  opens the login screen on a free VT. Logging in as someone already logged
  in returns to their VT; Back returns to the session that asked.
- **Automatic login:** `autologin = USER` in `/etc/crystal/greeter.conf`,
  set by Refract › Users & Accounts › Log in automatically (through
  Crystal's Polkit helper, which runs `crystal-greeter --set autologin
  USER|none`). It applies once per boot.
- **Fingerprints, security keys, smart cards:** while someone is selected,
  a second worker runs the PAM service `crystal-fingerprint`
  (`pam_fprintd`) beside the password; either logs in. The `crystal-greeter`
  and lock screen (`crystal-lock`) services ask a registered FIDO2 key
  (`pam_u2f`) or smart card (`pam_pkcs11`) first. Missing modules are
  skipped.
- The daemon sleeps in `poll`; the only timer is the restart back-off of a
  login screen that keeps crashing.

```sh
session/install.sh --greeter          # root-owned install in /usr/lib/crystal, PAM,
                                      # sysusers, tmpfiles, portal, udev rules, unit
session/install.sh --enable-greeter   # same, plus disable the current DM and enable
                                      # crystal-greeter.service (reboot to switch)
```

Go back with `sudo systemctl disable crystal-greeter.service && sudo
systemctl enable greetd.service`. The personal install
(`~/.local/lib/crystal`) still wins over `/usr/lib/crystal` in
`crystal-session`, so development builds keep working under it.

**Administrator changes** in Refract (accounts, lid and hibernate policy,
the disk password, system updates and removals) run
`pkexec /usr/lib/crystal/crystal-admin ACTION`. Polkit matches the action
in `session/org.crystal.admin.policy` and the shell's agent asks for an
administrator; the helper checks every argument. It must be root-owned, so
`--system` and `--greeter` install it into `/usr/lib/crystal` even for a
personal install. Without it those controls say so.

**Accessibility consumers need a root-owned install.** The screen reader
and the agent are spawned, and executables next to the compositor count as
Crystal's own apps, only when the binaries and every directory above them
are owned by root and not group- or world-writable (for example
`/usr/lib/crystal`). The `~/.local/lib/crystal` install above is writable
by any process of your user, so it gets no consumers and no Crystal apps
for the agent's default allow-list (`plan/accessibility_agent_spec.md`,
H1). For development only, `crystal-comp --insecure-dev-consumers` lifts
the check and prints a warning.

## GPU rendering

On DRM, Crystal composes with Vulkan by default, loaded at runtime with
`dlopen`, so there is no build dependency. The software renderer remains
the fallback and the reference for the goldens. Vulkan draws straight into
tiled scan-out images and repaints only damage. It also offers
`zwp_linux_dmabuf_v1`, so GL and Vulkan clients (Firefox, mpv, alacritty,
games) share GPU buffers without copies. The pointer uses the hardware
cursor plane. A Vulkan failure switches the running session to software.

```sh
# Refract › Displays › Rendering › Software, applied at the next sign-in.
# Overrides, e.g. from a text console when the GPU shows no picture:
echo software > ~/.local/state/crystal/renderer   # or CRYSTAL_RENDERER=software
cargo run --release -p crystal-comp --example frame_profile -- --gpu
cargo run -p crystal-comp -- --backend offscreen --debug-app vkcube \
    --debug-app-arg --wsi --debug-app-arg wayland
```

`--backend offscreen` runs the whole session with Vulkan into an image that
is never shown. Use it to test the GPU path and client dma-bufs without a
VT. It does not pace frames to a display. Architecture and measurements:
`plan/ui_design_spec.md` (Rendering), and `plan/crystal_ui_framework.md`
(GPU content) for apps.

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
cargo run -p crystal-acceptance -- --case idle   # or damage, or any scene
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

`wp_color_management_v1` (version 1) describes the output and accepts
parametric surface descriptions; see Color, Night Light, and HDR above.

`wp_presentation` reports when each content update reached the screen, on
`CLOCK_MONOTONIC`, with the frame's sequence number, for video players and
games that pace themselves. The time is sampled when the frame is
submitted, so it carries no vsync or hardware-clock flags. A second commit
before the frame discards the first update's feedback, as does destroying
the surface.

`xdg_wm_dialog_v1` and `xdg_toplevel.set_parent` make dialogs: they float,
open centred over their parent, stay stacked above it, and a modal dialog
takes its parent's focus. `xdg_toplevel_icon_manager_v1` (preferred size
48) lets a window set its own icon: Crystal reads the best-fitting SHM
buffer once, when the icon is assigned, and keeps it at 48px (9 KiB) or
smaller, plus a 16px copy for the title bar. The taskbar uses it, or the
stock icon name, for apps without a logo. `xdg_toplevel_drag_manager_v1`
moves a window with a drag-and-drop operation (tearing out a browser tab)
and leaves it out of drop-target hit testing.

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

The shell is one `crystal-ui` app on the framework's run loop: one poll set
(the compositor socket, config inotify, kernel uevents, a PulseAudio
subscription, the D-Bus notification waker, and child exit notifiers) and one
retained widget tree per surface. Its surfaces:

- **Wallpaper:** a one-shot buffer per change (preset gradient or PNG with
  aspect-cover scaling). Nothing of it stays resident in the shell.
- **Taskbar:** floating glass 8px from the bottom and sides, 48px high,
  reserving 64px. Left: workspaces 1–5 plus occupied or active higher ones
  (scroll to switch) and the tiling/floating button. Centre: Start and the
  app glyphs with running and focused indicators (click focuses, cycles,
  switches workspace, minimizes, or launches; middle-click opens a new
  window; right-click opens "New window" / "Close window"). Right: the status
  button and the clock with the unread badge.
- **Start** (Super tap, Super+R, the Start button): search over apps, settings
  actions, and recent files (`recently-used.xbel`) with arrow keys and Enter,
  the pinned grid, recent files, the user, and the power menu. The shell owns
  the search; the compositor only forwards the Super tap and gives Start the
  keyboard while it is open.
- **Quick Settings** (status button, Super+A): Wi-Fi, Bluetooth, Do not
  disturb, and Power saver tiles, brightness and volume sliders, the layout
  radio cards, and the battery line. These values live in `config.json` and
  are shared with Refract (`crystal-refract --do-not-disturb on`, `--volume
  40`, …). Power saver turns blur and motion off, and turns on by itself at
  15% battery.
- **Level OSD** (volume, mute, microphone-mute, and brightness keys): the
  compositor opens every device that has these keys (laptops often put them
  on separate "Consumer Control" or "Video Bus" devices) and forwards them to
  the shell over `media_key`, never to windows. The shell steps the default
  PulseAudio sink or the backlight by 5% and shows a 260px glass pill with a
  level bar above the taskbar for 1.5s on one deadline timer. Its surface
  exists only while it shows, and the new levels are saved once it goes. New
  banners play the alert sound and volume changes play a feedback tick
  (Refract › Sound); both are synthesized and kept in the audio server's
  sample cache.

While a panel is open the compositor sends pointer input only to shell
popovers and closes the panel on any other click (`set_active_panel`).
Popovers fade and rise over 160ms; `animations`, `--no-animations`, and Power
saver make that instant. `--open start|quick-settings|centre` and
`--open-desktop-menu` open a panel at startup for goldens.

Status values come from events: battery and backlight from kernel uevents
(after a burst the socket leaves the poll set until the next minute, so a
battery driver that reports twice a second costs one wakeup a minute), volume
from PulseAudio subscribe events, and configuration from inotify. Network
state has no event source and is sampled on the clock's minute boundary and
when Quick Settings opens. The clock wakes once a minute, on the minute.
Wi-Fi and Bluetooth tiles record the user's choice; Crystal has no radio
control API yet. Sleep, Restart, and Shut down act on the machine only in a
DRM session; nested and headless sessions end the Crystal session instead.

Notifications follow `plan/ui_design_spec.md`. One banner, 380px at the top
centre, shows the newest notification on the shell's notification role; a new
one replaces it on the same surface, so a burst costs one surface and one
rebuild. The banner's only timer is its deadline (`banner_seconds`: 3, 5, or
8; default 5). Hovering clears the deadline, leaving restarts it, and while it
waits nothing redraws. When it expires, or on ✕ or an upward swipe, the banner
lifts away (220ms; it drops in over 280ms) and unmaps; a click opens the app
and removes the notification. Do not disturb skips the banner and only counts
the notification on the clock's badge.

The notification centre opens from the clock button or Super+N: 420px glass
at the top centre over a light scrim the compositor draws, so no full-screen
buffer exists. It shows a 52px clock and the date, a Do not disturb pill,
Clear all, and the list grouped by app: larger groups collapse into a stack
("N more from App") that expands with Show less and Clear. Opening it clears
the badge; relative times are fixed when it opens. History is 50 text-only
notifications. Repeat `--notification SUMMARY` to inject deterministic
notifications while debugging or capturing golden frames; with
`--open centre` they appear in the centre.

The shell includes an in-tree D-Bus client/server wire implementation with
EXTERNAL authentication, bounded little-endian framing, `Hello`, and
`RequestName`. When the standard name is free it serves
`org.freedesktop.Notifications` methods for `Notify`, `CloseNotification`,
`GetCapabilities`, and `GetServerInformation`, emits `NotificationClosed`, and
feeds live calls to the shell. Its thread drops notifications from apps in
`muted_apps` (Refract's per-app Allow switches) without waking the shell, and
it wakes the shell once per burst: only when no further message already waits
on the bus. In a nested host session it never
replaces an existing notification daemon; ownership conflicts are reported as
an explicit unavailable state. `--wait-for-notification` delays frame capture
until the banner has mapped.

## Configuration

Shared schema-version-1 configuration lives at
`$XDG_CONFIG_HOME/crystal/config.json`. It covers theme, accent, wallpaper,
blur, animations, `us`/`gb` keyboard layout, the Quick Settings state, the
banner time (`banner_seconds`), muted apps (`muted_apps`), taskbar pins
(`taskbar_pins`: app ids or absolute program paths), and extra program
runners (`runners`). Lattice and the taskbar run program files through
`crystal_ui::runner`: configured runners match by extension and come
first, then AppImages, then native executables with the execute bit. A
runner for Windows programs looks like this:

```json
"runners": [
  { "name": "Wine", "extensions": ["exe", "msi"], "command": ["wine", "%f"] }
]
```

`%f` is the file's path (appended when absent). Runners ask before a
file's first run unless they set `"confirm": false`. Writes use a same-directory
temporary file, fsync, atomic rename, and parent-directory fsync. The shell
watches atomic replacements through inotify, applies theme changes live, keeps
the last valid configuration after malformed edits, and displays a visible
configuration-error notification. `crystal-refract` currently provides the
command-line configuration editor, for example
`crystal-refract --accent '#00d4ff' --blur 12 --wallpaper ~/Pictures/desktop.png`
or `crystal-refract --banner-seconds 8 --notifications crystal.onyx off`.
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

Lattice uses the retained Crystal UI framework for its Places sidebar, attached
tabs, grouped grid and list views, and compact Places drawer. The folder view
builds widgets only for nearby rows and watches the current directory with
inotify. Its shared context menus provide clipboard and file actions, stored
ZIP archives, and freedesktop Trash with restore. Ctrl+T opens a tab and
Ctrl+Shift+C copies the selected path. New items start in the inline rename
field.

The compositor starts a separate borderless Lattice instance for desktop
shortcuts and the contents of `~/Desktop`. Its background menu controls icon
size, visibility, sorting, and snap to grid. If that instance is unavailable,
the shell provides a fallback desktop menu with file operations disabled.
Use `--open-context-menu` to open the file manager's menu in a capture.

## Acceptance tests

Run the acceptance suite under a scale-1 Wayland host with the DejaVu Sans and
DejaVu Sans Mono fonts installed. CI uses a private headless Weston session so
host input and unrelated client activity cannot affect the idle sample.

```sh
cargo run -p crystal-acceptance
cargo run -p crystal-acceptance -- --audit-lock
```

The default suite measures ten seconds of idle context switches and resident
memory with all four apps open, checks damage over 60 frames of a floating
window drag, and compares the captured desktop on Aurora and Midnight at
1280×720, 1920×1080 and 390×844 with committed PNGs. The action sheet and
switcher are phone states. Floating layout applies to desktop sizes. The UI
test dump checks foreground and backdrop luminance while painting visible
text in each scenario.

Use `--list` to see the capture scenarios and `--case NAME` to select one
without running the idle, memory and drag checks. Use `--update` to refresh
reviewed visual baselines and `--golden-dir DIR` to select another directory.
The runner finds the binaries beside its own executable in Cargo's target
directory. Use `--no-build` to reuse those binaries.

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
- Direct sessions compile full XKB keymaps (international layouts, variants,
  dead keys, Compose, AltGr, and per-window layout switching) via runtime-loaded
  `libxkbcommon.so.0`. Nested sessions use the host keymap.

## Licence

GPL-3.0-or-later.
