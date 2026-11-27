# Crystal Desktop 1.0 Roadmap

This document tracks everything still missing for **Crystal Desktop** to reach
**1.0** — daily-driver parity with KDE Plasma, GNOME, Windows 11, and macOS —
while preserving Crystal's core priorities from `CLAUDE.md` (**zero idle
wakeups**, **tight resident memory**, and **strict `crystal-sys` OS boundary**).

> **Distro assumption:** The target Linux distribution ships **Bazaar**
> (GTK4/libadwaita Flatpak software center) for app discovery and installation.
> Crystal does **not** need to build a native app store, but it *must* provide
> first-class Flatpak, portal, Polkit, and keyring integration so Bazaar and
> Flathub apps work seamlessly.

---

## Current Baseline (0.1)

Already implemented in this workspace:

- **Compositor (`crystal-comp`):** Custom Rust Wayland server (30 globals),
  DRM/KMS + Vulkan GPU compositing + `zwp_linux_dmabuf_v1` +
  `wp_linux_drm_syncobj_manager_v1` + software fallback + hardware cursor plane.
- **Window management:** Dwindle tiling + floating toggle, edge snapping,
  workspaces 1–9, phone layout (`< 640px`), PAM screen lock (`lock.rs`), and a
  custom accessibility broker (`a11y.rs`).
- **Shell (`crystal-shell`):** Floating taskbar, Start launcher, Quick Settings,
  iOS-style notifications (`org.freedesktop.Notifications`),
  `StatusNotifierItem` / `dbusmenu` system tray, text clipboard history
  (`Super+V`), OSD, pure-Rust PipeWire/PulseAudio mixer, and NetworkManager /
  BlueZ D-Bus clients.
- **Apps:** Onyx (terminal), Lattice (file manager + desktop icons), Refract
  (21-page settings), Beryl (notes), and Quartz (task manager).
- **App discovery:** `crystal-ui/src/apps.rs` already scans
  `~/.local/share/flatpak/exports/share/applications` and
  `/var/lib/flatpak/exports/share/applications`.

---

## Flatpak & Bazaar Readiness

Bazaar and every sandboxed Flatpak app installed through it depend on these
desktop services.

- [ ] **Session service policy (`session/crystal-session`)**
  - Remove `GTK_USE_PORTAL=0` and stop masking `flatpak-portal.service`,
    `flatpak-session-helper.service`, `flatpak-oci-authenticator.service`,
    `xdg-desktop-portal*.service`, `xdg-document-portal.service`,
    `xdg-permission-store.service`, and `gnome-keyring-daemon.{service,socket}`
    for sessions using Bazaar/Flatpak.
  - Keep them **socket-/D-Bus-activated on demand** so idle sessions still
    maintain zero wakeups.
- [ ] **XDG Desktop Portals (`xdg-desktop-portal`)**
  - Implement `xdg-desktop-portal-crystal` (or bridge to `crystal-shell` /
    `crystal-comp`) covering:
    - `org.freedesktop.portal.Settings` — publish `color-scheme` (derived from
      Crystal's adaptive wallpaper brightness) and `accent-color` so Bazaar and
      other GTK4/libadwaita/Qt/Electron apps match Crystal automatically.
    - `FileChooser` — wire to Crystal's native `FileChooser` widget / Lattice.
    - `OpenURI`, `Notification`, `Inhibit`, `GlobalShortcuts`.
    - `Screenshot` and `ScreenCast` (PipeWire video stream) for browser screen
      sharing, OBS, Discord, etc.
  - Ship a `/usr/share/xdg-desktop-portal/crystal-portals.conf` routing table
    (with `xdg-desktop-portal-gtk` as an interim fallback where needed).
- [ ] **Graphical Polkit Authentication Agent (`org.freedesktop.PolicyKit1`)**
  - Register a Polkit agent in `crystal-shell` that renders a Crystal Glass
    authentication modal over the compositor scrim.
  - Required for system-wide Flatpak installs/updates/remotes in Bazaar and for
    admin actions in Refract (`updates.rs` currently falls back to terminal
    `sudo`).
- [ ] **Secret Service / Keyring (`org.freedesktop.secrets`)**
  - Provide or integrate a standards-compliant keyring (`oo7` /
    `gnome-keyring-daemon` unlocked via PAM on login) so Bazaar/Flathub apps
    (browsers, chat, mail, VS Code, Nextcloud) and Refract Wi-Fi profiles can
    store credentials securely.
- [ ] **Live Flatpak app refresh**
  - Watch Flatpak export directories (or re-scan when Start opens) so apps
    installed or removed in Bazaar appear/disappear immediately in Start and
    the taskbar without restarting `crystal-shell`.

---

## Multi-Monitor, Real HiDPI & Display Pipeline

- [ ] **Multi-monitor DRM/KMS (`crates/crystal-comp/src/drm/mod.rs`)**
  - Replace single-output selection (`outputs.into_iter().next()`) with dynamic
    multi-output management (internal panel + HDMI/DP/USB-C docks).
  - Support display hotplug (udev/DRM events), independent refresh rates,
    extend/mirror/single modes, rotation/transforms, and persistent per-setup
    display profiles in `config.json` + Refract › Displays.
  - Per-output workspaces, floating/tiling bounds, and taskbar placement.
- [ ] **Real HiDPI & Fractional Scaling**
  - Wire `wp_fractional_scale_manager_v1` (currently fixed at `120` / 1.0× in
    `inner.rs`) to per-output scale factors (100%, 125%, 150%, 175%, 200%).
  - Separate logical desktop coordinates from physical scan-out pixels in both
    Vulkan and software renderers, plus `crystal-ui` crisp text/icon scaling.
- [ ] **Color Management, Night Light & HDR**
  - Night Light / color-temperature adjustment (CRTC gamma/CTM or shader pass)
    with sunrise/sunset or manual schedule in Refract.
  - ICC profile loading and `wp_color_management_v1`.
  - 10-bit / HDR scan-out and tone mapping on Vulkan DRM.
- [ ] **Gaming & Multi-GPU**
  - Variable Refresh Rate (VRR / FreeSync / G-Sync) per output.
  - `wp_tearing_control_v1` (async page flips for fullscreen games).
  - Hybrid / multi-GPU (PRIME / Optimus) dma-buf import and scan-out fallback.

---

## App Compatibility, Input & Internationalization

- [ ] **XWayland Integration**
  - Spawn rootless `Xwayland` on demand (socket-activated to preserve zero idle
    cost when unused) and bridge X11 windows, clipboard, DnD, and cursor shape
    into `crystal-comp`.
  - Unlocks Steam, older Wine/Proton games, and legacy X11 Flatpaks from
    Bazaar.
- [x] **Full Keyboard Layouts (XKB)**
  - Replace the hardcoded US/GB table in `crates/crystal-comp/src/drm/keymap.rs`
    with full XKB keymap support (all international layouts, variants, dead
    keys, Compose sequences, AltGr, and per-window layout switching).
- [ ] **Input Method Editors (IME)**
  - Upgrade `zwp_text_input_manager_v3` in `inner.rs` from a compatibility stub
    to a real IME bridge (`zwp_input_method_v2` / IBus / Fcitx5) for CJK and
    complex script input.
- [ ] **Complex Text Shaping, BiDi & Emoji (`crystal-renderer/src/font.rs`)**
  - Add complex script shaping (Arabic, Indic, Thai, combining marks), RTL/BiDi
    layout, color emoji (`COLRv1`/`CBDT`), and multi-font fallback chains.
- [ ] **Touchscreen, Stylus & Gestures**
  - Complete `wl_touch` routing (`inner.rs`) for multi-touch screens and the
    phone/tablet layout.
  - Add `zwp_tablet_v2` for stylus/drawing tablets (pressure, tilt, proximity).
  - Add 3-/4-finger touchpad gestures (workspace swipe, overview pinch).
  - Add an on-screen virtual keyboard for touch/2-in-1/phone sessions.

---

## Desktop Shell, Workflow & Accessibility

- [ ] **Desktop Window Switcher (`Alt+Tab`) & Workspace Overview**
  - Implement a desktop `Alt+Tab` switcher with live window thumbnails
    (`Super+Tab` is currently phone-only).
  - Add a Mission Control / Overview mode showing all windows and workspaces at
    a glance with drag-between-workspaces.
- [ ] **Screenshots, Screen Recording & Remote Desktop**
  - Built-in interactive screenshot/snipping tool (region, window, full screen,
    delay, copy-to-clipboard, save, basic annotation).
  - Screen recording backed by `ext-image-copy-capture` / PipeWire screencast.
  - Remote desktop support (RDP/VNC server or `gnome-remote-desktop` /
    `wayvnc`-compatible capture protocol).
- [ ] **Shell & Notification Depth**
  - **MPRIS media controls** in Quick Settings and the lock screen.
  - **Calendar / agenda popover** on the taskbar clock.
  - **Rich notifications:** action buttons, inline replies, and image previews
    (currently text-only).
  - **Rich clipboard history:** support images and copied files in
    `crystal-shell/src/clipboard.rs` (currently text-only).
  - **Protocol completeness:** `ext_session_lock_v1`, `ext_idle_notify_v1`, and
    (if third-party bars/widgets are desired) `wlr-layer-shell`.
- [ ] **Mainstream Accessibility (AT-SPI2 & Vision/Motor Aids)**
  - Bridge or coexist with **AT-SPI2** (`NO_AT_BRIDGE=1` is currently forced in
    `crystal-session`) so screen readers work with third-party GTK, Qt,
    Firefox, Chromium, and Electron apps alongside `crystal_a11y_v1`.
  - Add compositor-level screen magnifier/zoom, colorblind filters, and
    sticky/slow/bounce keys in Refract › Accessibility.

---

## System Administration, Hardware & App Ecosystem

- [ ] **Finish Refract Settings Backends (`crates/crystal-refract`)**
  - User account creation, avatar, and password management (currently
    unavailable in `pages.rs`).
  - Wi-Fi new-network credential entry and hidden networks (beyond saved
    profiles).
  - Disk encryption status/management and per-app camera/microphone/location
    permission records (tied to `xdg-permission-store`).
  - Printing (CUPS discovery, printer setup, job queue) and scanning (SANE).
  - Power policies: lid-close action, suspend-then-hibernate, and
    `power-profiles-daemon` / `tuned` integration.
- [ ] **Lattice File Manager Upgrades (`crates/crystal-lattice`)**
  - Removable drive mounting/ejecting (`udisks2`) and phone MTP access.
  - Network shares (SMB, SFTP, WebDAV).
  - Async thumbnail generation (images, video frames, PDFs) with bounded cache.
  - Full archive support (compressed ZIP, tar.gz, tar.zst, 7z) beyond stored
    ZIP.
- [ ] **Core Consumer Apps (Native vs. Default Bazaar Flatpaks)**
  - Decide for each whether to ship a lightweight `crystal-ui` app or a curated
    Flathub/Bazaar default:
    - Image viewer, PDF/document viewer, media player (video/audio),
      calculator, and calendar/contacts/mail.
- [ ] **Desktop Search**
  - Optional low-power file/content indexer for Start search (beyond apps,
    settings, and `recently-used.xbel`).
- [ ] **Third-Party Visual Cohesion**
  - Sync Crystal's adaptive theme, accent color, font, and cursor theme to
    GTK3/GTK4, Qt5/Qt6, and Electron apps via `org.freedesktop.portal.Settings`
    and XDG config exports.
- [ ] **Login Experience & Multi-User**
  - Polished Crystal-themed greeter (or `greetd` theme) and fast user switching
    via `logind`.

---

## 1.0 Release Gates & Verification

Before tagging **1.0.0**, all of the following must pass:

1. **Energy & Memory Budgets:** Idle compositor + shell remain at ~0 wakeups
   (socket/D-Bus activation only for portals, XWayland, and keyring) and within
   the documented resident memory ceiling.
2. **Bazaar & Flathub Smoke Suite:** Fresh install of Bazaar, installing and
   running GTK4, Qt6, Electron, and XWayland Flatpaks, verifying file chooser,
   URL open, screen sharing, Polkit prompt, keyring persistence, and adaptive
   light/dark theme sync.
3. **Hardware Matrix:** Multi-monitor hotplug, fractional scaling (125%/150%),
   suspend/resume, VT switching, Bluetooth audio profiles, Wi-Fi join, and
   Vulkan + software fallback verified on Intel, AMD, and NVIDIA/nouveau or
   NVK.
4. **Workspace Checks:** `cargo fmt`, `cargo test --workspace --all-targets`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `crystal-acceptance --audit-lock`, and portability tests all green.
