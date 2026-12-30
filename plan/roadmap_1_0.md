# Crystal Desktop 1.0 Roadmap

Tracks remaining work for **1.0** (daily-driver parity with Plasma, GNOME,
Windows 11, and macOS while keeping **zero idle wakeups**, **tight resident
memory**, and the **`crystal-sys` OS boundary**). Finished items are deleted;
history lives in git.

> **Distro assumption:** Crystal Linux ships **Bazaar** (GTK4/libadwaita
> Flatpak store) for app discovery. Crystal provides portals, Polkit, and
> keyring; Refract handles updates and removal.

---

## Actionable Now (Can Build & Test Here)

- [ ] **Compositor: one poll set for inner Wayland clients** (`crates/crystal-comp/src/inner/`)
  - Serve all inner Wayland clients (including sandboxed ones) from the
    compositor's single poll set instead of one thread per client (`CLAUDE.md`).
- [ ] **Crystal Linux: image updates & recovery key in UI**
  - Refract › Updates: on image-based systems
    (`/usr/lib/crystal-linux/crystal-update-run`), show installed/pending image
    versions (`systemd-sysupdate list`), last `crystal-update` run, and restart;
    hide package removal.
  - First-run setup: offer `crystal-secure-setup` (recovery key, optional TPM2 + PIN).
- [ ] **Touchpad gestures & on-screen keyboard**
  - 3- and 4-finger touchpad gestures for workspace swipe and overview.
  - Phone home-bar touch gestures (currently treated as pointer).
  - On-screen keyboard (`zwp_virtual_keyboard_v1` / input-method) for touch,
    2-in-1, and phone sessions.
- [ ] **Non-systemd portability (optional)**
  - Call logind/elogind D-Bus `Suspend`/`Reboot`/`PowerOff` from greeter instead
    of `systemctl`, support `/etc/elogind/*.conf.d` in `crystal-admin`, and
    handle `pam_elogind.so`.
- [ ] **Later memory/perf optimizations & minor hardening**
  - Drop software renderer's shadow framebuffer (only when scan-out readback
    cost allows), render procedural wallpapers on demand into damage, release
    shadow/glass buffers while blanked or lid-closed.
  - Minor audit follow-ups (low risk): explicit per-consumer cap on
    `A11yHub` `Consumer::events` before flush (`crates/crystal-comp/src/a11y.rs`),
    saturating/zero-alpha masking for faded untrusted ARGB in
    `Canvas::blit_window_buffer` (`crates/crystal-renderer/src/canvas.rs`), and
    clamping `crystal-ime` `Repeat::due` rate (`crates/crystal-ime/src/keys.rs`).

---

## Blocked on Hardware / Physical Constraints

Cannot be implemented or verified without the target hardware:

- [ ] **Multi-monitor & docks** (`crates/crystal-comp/src/drm/mod.rs`)
  - Live test the multi-display DRM backend on docks (HDMI/DP/USB-C, MST),
    two displays on one CRTC-poor GPU, and hotplug while blanked or on another VT.
  - Live test per-screen taskbars and Refract › Displays arrangement on the
    eDP + 4K HDMI machine (drag, keyboard `1`–`9`/`Shift+Arrows`, 200% on the
    4K, pointer crossing).
  - Banners on the focused screen, per-screen wallpaper choice, and choosing
    the main display; screenshots and capture of displays other than the
    primary.
  - Rotation, mirror/single modes, saved profiles in Refract › Displays, window
    restore on reconnect, and lid-closed docked mode.
- [ ] **Multi-GPU & VRR**
  - Variable refresh rate (VRR / FreeSync / G-Sync) per output.
  - Hybrid GPU (PRIME / Optimus): secondary GPU buffer import and "Launch using
    dedicated GPU" in Start.
- [ ] **Hardware-specific input & displays**
  - Tablet pads (`zwp_tablet_pad_v2`: express keys, rings, strips, dials) and
    per-output tablet mapping.
  - `wp_drm_lease_device_v1` for VR headsets.
  - Live test HDR on the PDM280UHD over HDMI (EDID: PQ, BT.2020, 486 cd/m²;
    i915 connector has `HDR_OUTPUT_METADATA`, `Colorspace`, `max bpc`), and
    HDR video in a browser on it (YouTube's HDR formats).
  - Real HDR display, touchscreens, and multi-vendor GPU verification (Intel,
    AMD, NVIDIA proprietary & NVK, Vulkan + software fallback).

---

## Needs Live / Manual Testing Later

Code is implemented and unit-tested, but requires a real VT/DRM session, VM, or
live devices to verify:

- [ ] **DRM / real VT:** input broker on a real VT, two `renderD128` descriptors
  instead of three, per-frame wakeups with a busy client (2 on main thread
  nested), suspend/resume, VT switching.
- [ ] **Greeter & auth:** non-blocking session start, typed user names ("Someone
  else…"), Polkit multi-prompt flow, rfkill-driven Wi-Fi toggle & `nmcli --ask`
  stdin password.
- [ ] **Shell & apps:** capture launcher & pacing, `wifi-slash` icon,
  Wi-Fi/Bluetooth devices connecting mid-scan, Start picking up apps in
  subdirectories, Lattice thumbnail sandbox (with and without `bwrap`), Lattice
  SFTP with custom `UserKnownHostsFile`, JPEG/BMP wallpapers in Refract and the
  greeter.
- [ ] **Screen reader, VoiceOver-style:** on a touchscreen, every gesture in
  [accessibility.md](accessibility.md) "VoiceOver-Style Navigation" (explore,
  double-tap, swipes, two-finger rotor turn, three-finger curtain); the cursor
  ring at 125%/150% scale and following a moved window; the item chooser on a
  non-US layout; the curtain over the lock screen.
- [ ] **AI connection & AT-SPI bridge:** from a root-owned install (`--greeter`),
  add `crystal-agent` to an MCP client (Claude Code, Claude Desktop): the consent
  prompt names the client; Don't Allow, Reading Only, and Control behave as
  [accessibility.md](accessibility.md) I12 says; `list_apps` + `launch_app`,
  `manage_window` (close/minimize/maximize/restore/move workspace),
  `switch_workspace`, reading/acting on open popup menus, typing into Onyx/Beryl
  fields, filling a website password field with `type_text` (never read back),
  `press_keys`/`click`/`scroll` in a tree-less app and a click refused over a
  polkit or power prompt, `drag` of a file from Lattice into a GTK or Qt app and
  from a browser onto the desktop, the taskbar eye ending the session, and a new
  session asking again. No wakeups while no AI client is connected. Also verify
  Qt6 and Firefox apps through `crystal-atspi` alongside GTK4/Chromium (already
  verified live).
- [ ] **Lattice drag and drop with a real mouse:** at 125%/150% text scale,
  drop files on tabs, Places rows (sidebar and the compact drawer), and
  folders; drag between two Lattice windows, from Lattice into Firefox and a
  GTK app, and from those into Lattice; a window move by its title bar right
  after a drop.
- [ ] **Crystal Linux & Flatpak:** A/B rollback after 3 failed boots; Bazaar +
  Flathub smoke suite (GTK4, Qt6, Electron, X11 Flatpaks: file chooser, URLs,
  screen sharing, Polkit, keyring persistence, theme sync).

---

## 1.0 Release Gates

1. **Energy & memory:** zero idle wakeups (portals, XWayland, keyring on demand)
   and release RSS within documented budgets ([design.md](design.md)).
2. **Bazaar & Flathub smoke suite:** passes across GTK4, Qt6, Electron, and X11.
3. **Hardware matrix:** multi-monitor hotplug, 125%/150% fractional scaling,
   suspend/resume, VT switch, Bluetooth audio, Wi-Fi join, touchscreen, and
   Vulkan + software on Intel/AMD/NVIDIA.
4. **Accessibility:** `crystal-reader` reads Crystal, GTK, and Qt apps; every
   shell surface works by keyboard alone (WCAG 2.2 AA).
5. **Workspace checks:** `cargo fmt`, `cargo test --workspace --all-targets`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `crystal-acceptance --audit-lock`, and portability tests all green.
