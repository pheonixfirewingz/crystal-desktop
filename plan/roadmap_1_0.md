# Crystal Desktop 1.0 Roadmap

This document tracks everything still missing for **Crystal Desktop** to reach
**1.0**: daily-driver parity with KDE Plasma, GNOME, Windows 11, and macOS.
It keeps Crystal's priorities from `CLAUDE.md`: **zero idle wakeups**, **tight
resident memory**, and the **`crystal-sys` OS boundary**.

Sections are independent checklists. Pick from them in any order.

> **Distro assumption:** the target distribution ships **Bazaar**
> (GTK4/libadwaita Flatpak software center) for app installation. Crystal does
> not build its own app store, but it must give Flatpak apps working portals,
> Polkit, and a keyring.

---

## Current Baseline

Already implemented (as of `f7ead97`, 2026-11-30):

- **Compositor (`crystal-comp`):** Rust Wayland server; DRM/KMS with Vulkan
  compositing, `zwp_linux_dmabuf_v1`, explicit sync
  (`wp_linux_drm_syncobj_manager_v1`), a software fallback, and a hardware
  cursor plane. Also implements fractional scaling, viewporter, presentation
  time, pointer constraints and relative pointer, idle and shortcuts
  inhibitors, primary selection, cursor shape, xdg-activation, xdg-decoration,
  xdg-dialog, toplevel drag and icon, single-pixel buffers, and
  `wp_color_management_v1`.
- **Display:** fractional output scaling, Night Light, ICC calibration, and HDR
  output (16F compose + PQ encode).
- **Input:** full XKB layouts with per-window layout switching; touchpad
  two-finger scrolling and tap-to-click.
- **Window management:** dwindle tiling with a floating toggle, edge snapping,
  workspaces 1–9, phone layout (`< 640px`), a PAM lock screen, and a
  Crystal accessibility broker (`crystal_a11y_v1`).
- **Shell (`crystal-shell`):** floating taskbar, Start (All apps, pins, file
  search), Quick Settings, notifications with Do Not Disturb,
  `StatusNotifierItem`/`dbusmenu` tray, text clipboard history (`Super+V`),
  OSD, a PipeWire/PulseAudio mixer, and NetworkManager/BlueZ clients.
- **Flatpak integration:** session service policy that allows portals on
  demand; a `crystal` portal backend (`Settings`, `FileChooser`, `OpenURI`,
  `Notification`, `Inhibit`, `GlobalShortcuts`, `Screenshot`, `ScreenCast`);
  a graphical Polkit agent; and live app refresh through inotify.
- **Text:** complex-script shaping, BiDi, and colour emoji in
  `crystal-renderer`.
- **Apps:** Onyx (terminal), Lattice (files and desktop icons), Refract
  (settings), Beryl (notes), and Quartz (task manager).
- **Login:** `crystal-greeter` with PAM session workers, fast user switching,
  and a fade handoff into the session.

---

## Flatpak & App Platform

- [ ] **Secret Service / keyring (`org.freedesktop.secrets`)**
  - `crystal-session` still masks `gnome-keyring-daemon`. Ship or integrate a
    keyring (`oo7` or `gnome-keyring-daemon`) unlocked by PAM at login, so
    browsers, mail and chat clients, VS Code, Nextcloud, and Refract Wi-Fi
    profiles keep their credentials.
  - Add the `org.freedesktop.portal.Secret` backend for sandboxed apps.
- [x] **Remaining portals**
  - Implemented `Access`, `Background` (autostart), `Account`, `Wallpaper`,
    `Print`, `Email`, `Location`, `Camera`, `RemoteDesktop`, `InputCapture`,
    `Clipboard`, and `DynamicLauncher` in `crystal-shell` (`portal.rs`), with a
    Crystal Glass permission dialog (`AccessDialog`) and expanded portal
    permission management in Refract › Privacy & Security (`xdg-permission-store`).
- [x] **`wp_security_context_v1`**
  - Implemented `wp_security_context_manager_v1` and `wp_security_context_v1`
    in `crystal-comp` (`inner.rs`) so Flatpak can tag sandboxed clients and
    have privileged globals refused to them.
- [x] **XDG autostart and session startup**
  - Implemented XDG autostart discovery, filtering (`OnlyShowIn`, `NotShowIn`,
    `Hidden`, `X-GNOME-Autostart-enabled`, `TryExec`), and launching in
    `crystal-ui::autostart` + `crystal-shell`, plus a **Startup Apps** page in
    Refract.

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
- [ ] **Clipboard and window protocols for third-party tools**
  - `ext_data_control_v1` (clipboard managers, password managers).
  - `ext_foreign_toplevel_list_v1` (third-party docks and switchers).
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
    today), pinned entries, and clearing items that password managers flag.
- [ ] **Screenshots, recording & remote desktop**
  - The portal `Screenshot` and `ScreenCast` paths exist. Add the user-facing
    tool: region, window, and full-screen capture with delay, copy, save, and
    basic annotation on `Print`.
  - Screen recording to a file (PipeWire stream plus encoder) with a stop
    button in the taskbar.
  - `ext_image_copy_capture_v1` for third-party capture tools.
  - Remote desktop (RDP server through the `RemoteDesktop` portal).
- [ ] **Colour picker**
  - A screen colour picker exposed through the `Screenshot.PickColor` portal.
- [ ] **Phone integration**
  - KDE Connect / GSConnect compatibility (notifications, file send,
    clipboard sync, media control), or document a supported third-party app.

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

## Security & Hardware

- [ ] **Administrator prompts through Polkit**
  - The Polkit agent exists. Move Refract's account, printer, power, and
    disk-password changes off `sudo -S` (`crystal-refract/src/admin.rs`,
    `updates.rs`) to Polkit actions with a shipped `.policy` file.
- [ ] **Biometrics and smart cards**
  - Fingerprint login and unlock through `fprintd`, with enrolment in
    Refract › Users.
  - Smart card / FIDO2 PAM support in the greeter and lock screen.
- [ ] **Firmware and devices**
  - Firmware updates through `fwupd`, in Refract › Updates.
  - Thunderbolt / USB4 device authorization (`boltd`).
  - Per-device battery levels for Bluetooth peripherals in Quick Settings.
- [ ] **Session lock and idle protocols**
  - `ext_session_lock_v1` and `ext_idle_notify_v1`, so third-party lockers
    and idle tools work. Crystal's own lock screen stays the default.
- [ ] **Location and time**
  - Automatic timezone and Night Light schedule from GeoClue.

---

## System & Data

- [ ] **Backup and restore**
  - Scheduled home backups (Btrfs/Snapper snapshots or restic) with restore in
    Lattice, like Time Machine and File History.
- [ ] **Parental controls and screen time**
  - App limits and usage time per user (`malcontent`-compatible).
- [ ] **Crash reporting**
  - Notify on crashed apps and collect `coredumpctl` traces for Crystal's own
    processes.

---

## System Administration Follow-ups

Refract accounts, Wi-Fi, encryption, permissions, printing and scanning, power
policy, Lattice drives, phones, shares, thumbnails, archives, recommended
Flathub apps, Start file search, theme export, and `crystal-greeter` are done.
Left over:

- [ ] **Guest sessions:** Refract stores the Guest switch, but the greeter
  offers no guest account (a throwaway user with a tmpfs home).
- [ ] **Live print queue:** the Printers page reads CUPS when it opens and
  after each change. A CUPS D-Bus notifier subscription would update it while
  a document prints.
- [ ] **SMB and WebDAV without GVFS:** they mount through `gio mount` and need
  the GVFS backends (`gvfs-smb`, `gvfs-dav`). SFTP uses sshfs.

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
