# Crystal Desktop 1.0 Roadmap

This document tracks everything still missing for **Crystal Desktop** to reach
**1.0**: daily-driver parity with KDE Plasma, GNOME, Windows 11, and macOS.
It keeps Crystal's priorities from `CLAUDE.md`: **zero idle wakeups**, **tight
resident memory**, and the **`crystal-sys` OS boundary**.

Sections are independent checklists. Pick from them in any order. Finished
items are removed; history lives in git.

> **Distro assumption:** the target distribution ships **Bazaar**
> (GTK4/libadwaita Flatpak software center) for app installation. Crystal does
> not build its own app store, but it must give Flatpak apps working portals,
> Polkit, and a keyring.

---

## Flatpak & App Platform

- [ ] **Secret Service / keyring (`org.freedesktop.secrets`)**
  - `crystal-session` still masks `gnome-keyring-daemon`. Ship or integrate a
    keyring (`oo7` or `gnome-keyring-daemon`) unlocked by PAM at login, so
    browsers, mail and chat clients, VS Code, Nextcloud, and Refract Wi-Fi
    profiles keep their credentials. The Secret portal (`crystal-shell`
    `keyring.rs`) stores sandboxed apps' keys there and fails until a daemon
    owns `org.freedesktop.secrets`.
- [ ] **Portals that are still stubs**
  - `Background.GetAppState` returns no apps, so the frontend may treat every
    Flatpak as running in the background and keep showing "running in the
    background" notifications. It should report each app's window state from
    the compositor (background / running / active).
  - `Print`: `PreparePrint` shows no dialog and returns empty settings.
    `Print` runs `lp` on the `/proc/self/fd` link target, which fails for
    pipes, memfds, and paths inside the sandbox. It needs a printer/page dialog
    and should send the fd's contents to CUPS.
  - `Location` and `Camera` handlers: upstream `xdg-desktop-portal` handles
    these in the frontend (GeoClue and PipeWire) and asks only `Access`, so
    these handlers are probably never called. Confirm, then drop them from
    `crystal.portal`.
- [ ] **Password managers**
  - Must work: KeePassXC, Bitwarden, 1Password, browser extensions, and
    command-line managers (`pass -c`, `gopass`, `rbw`). Without opening the
    clipboard to every client: no `ext_data_control_v1`, and no reading the
    clipboard without focus.
  - Copied secrets today (`crystal-comp/src/inner.rs`, `ClipboardHub`): the
    compositor records every copied text into the `Super+V` history
    (`record_text`), passwords included. When the password manager withdraws
    its offer to clear the clipboard (`wl_data_source.destroy`) or exits,
    `promote_or_clear_client_selection` keeps serving the captured text, so
    auto-clear does nothing.
  - Fix: honour the `x-kde-passwordManagerHint` MIME type (`secret`). Such a
    selection is never recorded in history, never kept after its source goes
    away, and Crystal clears it itself after a timeout if the app does not.
  - Command-line managers: let a client set (never read) the clipboard
    without focus only when its process descends from the focused window's
    process (for example `pass -c` typed into the focused Onyx window). The
    compositor checks the peer's pid against the focused client's process
    tree. Decide the interface: a set-only `ext_data_control_v1` (no offers
    ever sent, so `wl-copy` works unchanged) or a Crystal tool.
  - Credential storage for browsers and apps comes from the keyring item
    above.

---

## Multi-Monitor & Display

- [ ] **Multiple outputs (`crates/crystal-comp/src/drm/mod.rs`)**
  - Replace the single-output choice (`outputs.into_iter().next()`) with
    multi-output management: internal panel plus HDMI, DisplayPort, and USB-C
    docks.
  - Hotplug through udev/DRM events, independent refresh rates and scales,
    extend, mirror, and single-display modes, rotation, and saved profiles per
    monitor set in `config.json` and Refract › Displays.
  - Per-output workspaces, tiling bounds, and taskbar placement. Windows move
    back to their monitor when it returns.
  - Lid-closed docked mode (no suspend while an external monitor is attached).
- [ ] **Gaming & multi-GPU**
  - Variable refresh rate (VRR / FreeSync / G-Sync) per output.
  - `wp_tearing_control_v1` for async page flips in fullscreen games.
  - Direct scan-out of fullscreen client buffers.
  - `wp_content_type_v1` to pick refresh and scan-out policy for video and
    games.
  - Hybrid GPU (PRIME / Optimus): import buffers from the second GPU and
    launch apps on it ("Launch using dedicated GPU" in Start).

---

## App Compatibility & Input

- [ ] **XWayland**
  - Start rootless `Xwayland` on first X11 connection (socket-activated, no
    idle cost when unused). Bridge windows, clipboard, drag-and-drop, cursors,
    and scaling for X11 clients.
  - Needed for Steam, many Wine/Proton games, and older X11 Flatpaks.
- [ ] **Input methods**
  - `zwp_text_input_manager_v3` is a compatibility stub. Add
    `zwp_input_method_v2` and an IBus / Fcitx5 bridge for CJK and other
    composed input, with a candidate popup.
  - An emoji and symbol picker (`Super+.`, like Windows and macOS).
- [ ] **Touch, stylus & gestures**
  - Finish `wl_touch` routing (`inner.rs` rejects unsupported touch requests)
    for touchscreens and the phone layout.
  - `zwp_tablet_v2` for drawing tablets (pressure, tilt, proximity, pad
    buttons) with mapping to one output.
  - Three- and four-finger touchpad gestures: workspace swipe, overview, and
    `zwp_pointer_gestures_v1` for apps (pinch zoom in image viewers and
    browsers).
  - An on-screen keyboard for touch, 2-in-1, and phone sessions
    (`zwp_virtual_keyboard_v1` / input-method).
- [ ] **Remaining app protocols**
  - `wp_alpha_modifier_v1`, `xdg_toplevel_tag_v1`, and `xdg_system_bell_v1`.

---

## Window Management & Workflow

- [ ] **Window switcher and overview**
  - Desktop `Alt+Tab` with live thumbnails (`Super+Tab` is phone-only today).
  - An overview (GNOME Activities / macOS Mission Control / Windows Task
    View) with all windows and workspaces, drag between workspaces, and search.
- [ ] **Window placement controls**
  - Snap layouts on hovering the maximize button (Windows 11) and quarter
    tiling.
  - Always on top, Picture-in-Picture for video, and show desktop.
  - Window rules: per-app workspace, size, position, floating, and opacity.
  - Restore window positions and workspaces after logout (session restore,
    `xdg-session-management`).
- [ ] **Hot corners and shortcuts**
  - Configurable hot corners and a keyboard shortcuts editor in Refract with
    conflict detection.

---

## Shell & Notifications

- [ ] **Media and calendar**
  - MPRIS media controls in Quick Settings, the lock screen, and the
    notification area.
  - Calendar and agenda popover on the taskbar clock (CalDAV, or
    Evolution Data Server for compatibility).
  - Weather, world clocks, and a timer/alarm, like the Windows and GNOME panels.
- [ ] **Richer notifications**
  - Action buttons (`ActionInvoked`), inline replies, image previews
    (`image-data`), urgency, progress, and grouping per app. They are
    text-only now.
  - Notification history that survives a shell restart.
- [ ] **Richer clipboard history**
  - Images and copied files in `crystal-shell/src/clipboard.rs` (text-only
    today) and pinned entries.
- [ ] **Signed capture binary (the only way to see the screen)**
  - Policy: AI agents and apps operate the desktop through the accessibility
    tree (`crystal_a11y_v1`), never through pixels. Screen pixels leave the
    compositor through exactly one binary, signed to the compositor. No other
    process can capture, and there is no third-party capture protocol (no
    `ext_image_copy_capture_v1`, no wlr-screencopy).
  - The compositor verifies the binary before it serves any capture (as it
    does for the root-owned accessibility consumers) and refuses everyone
    else, including `crystal-shell`.
  - The binary asks the user every time: each screenshot, each recording, each
    screen-sharing stream, and each colour pick. Answers are never stored
    (no "always allow", no `xdg-permission-store` grant).
  - Screenshots: region, window, and full screen, with delay, copy, save, and
    basic annotation, on `Print`.
  - Recording to a file (PipeWire stream plus encoder) with a stop button in
    the taskbar.
  - Screen sharing: the portal `ScreenCast` stream comes from the binary,
    after its prompt.
  - Colour picker: `Screenshot.PickColor` runs inside the binary and returns
    only the chosen colour, never pixels.
  - Migrate the current paths onto it: the portal `Screenshot`, `PickColor`,
    and `ScreenCast` handlers in `crystal-shell`, and
    `crystal_shell_v1.request_capture` (removed once the binary exists).
    Refract's "Screen sharing" permission list goes once nothing stores a
    grant.
- [ ] **Close the screenshot portal holes now (before the signed binary)**
  - Today `crystal-shell` (`portal.rs`, `Screenshot` / `PickColor`) captures
    the whole screen as soon as it is called: no dialog, and the
    `interactive` option is ignored. The compositor writes the framebuffer to
    a file in `XDG_RUNTIME_DIR` (`crystal-comp/src/main.rs`,
    `write_shell_capture`), the shell saves a PNG to `~/Pictures/Screenshots`
    and returns its path. `PickColor` takes the same full capture and returns
    the centre pixel.
  - Who is asked today: a Flatpak app once (the frontend asks through
    Crystal's `Access` dialog and stores the answer in the permission store,
    so later captures are silent); an unsandboxed app never (the frontend
    skips the permission check without an app id).
  - Direct-call bypass: the backend does not check the D-Bus sender. Any
    unsandboxed process of the user can call
    `org.freedesktop.impl.portal.Screenshot.Screenshot` on `crystal-shell`'s
    bus name, skip `xdg-desktop-portal`, and get a silent full-screen capture.
  - Fix: show a shell confirmation before every `Screenshot` and `PickColor`
    (as `ScreenCast` already does on each `Start`), so a stored grant no
    longer matters; reject calls whose sender is not the `xdg-desktop-portal`
    process (`GetConnectionUnixProcessID`, then check the executable); and
    take the app id shown in the prompt from the frontend, never from the
    app.
  - Still interim: the shell keeps holding pixels until the signed binary
    replaces this path.

---

## Accessibility

- [ ] **AT-SPI2**
  - `crystal-session` forces `NO_AT_BRIDGE=1`. Bridge to or run beside
    AT-SPI2 so Orca and other screen readers work with GTK, Qt, Firefox,
    Chromium, and Electron apps alongside `crystal_a11y_v1`.
- [ ] **Vision aids**
  - Compositor-level magnifier and full-screen zoom.
  - Colour filters (colour-blindness correction, greyscale, inversion).
  - Larger cursor and text size options that apply to third-party toolkits
    (GTK/Qt settings via the portal).
- [ ] **Motor aids**
  - Sticky, slow, and bounce keys. Refract stores a `sticky_keys` flag, but
    the compositor does not act on it.
  - Mouse keys, click assist (dwell click), and visual alerts for the bell.

---

## 1.0 Release Gates

Before tagging **1.0.0**, all of these must pass:

1. **Energy and memory:** an idle compositor and shell make zero wakeups
   (portals, XWayland, and keyring start only on demand) and stay within the
   documented resident memory ceiling.
2. **Bazaar and Flathub smoke suite:** install Bazaar, then install and run
   GTK4, Qt6, Electron, and X11 Flatpaks. Check the file chooser, opening URLs,
   screen sharing, the Polkit prompt, keyring persistence, and theme sync.
3. **Hardware matrix:** multi-monitor hotplug, fractional scaling (125% and
   150%), suspend and resume, VT switching, Bluetooth audio profiles, Wi-Fi
   join, touchscreen, and Vulkan plus software fallback on Intel, AMD, and
   NVIDIA (proprietary and NVK).
4. **Accessibility:** Orca reads Crystal apps and a GTK and a Qt app;
   every shell surface works by keyboard alone.
5. **Workspace checks:** `cargo fmt`, `cargo test --workspace --all-targets`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `crystal-acceptance --audit-lock`, and the portability tests are green.
