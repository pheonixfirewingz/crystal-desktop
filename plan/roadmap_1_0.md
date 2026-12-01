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

## Networking

- [ ] **VPN**
  - Refract › Network and Quick Settings have no VPN support. Add
    NetworkManager VPN connections: WireGuard, OpenVPN and other plugins,
    importing `.conf` / `.ovpn` files, a Quick Settings toggle, and a status
    icon while connected.
- [ ] **Hotspot and proxy**
  - Wi-Fi hotspot (share the wired or mobile connection) with a QR code to
    join, like Windows Mobile hotspot and GNOME Wi-Fi Hotspot.
  - System proxy settings (manual and PAC) that apps and the `ProxyResolver`
    portal follow.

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

---

## Accessibility

- [ ] **Crystal screen reader**
  - The broker already serves trees to a `screen_reader` consumer
    (`crystal-comp/src/a11y.rs`), but no consumer binary exists yet. Build it:
    speech through speech-dispatcher or espeak-ng via `crystal-sys`, focus
    and caret tracking, navigation commands, and live-region announcements
    (`accessibility_agent_spec.md`, "Later stages" 1). Turned on from
    Refract › Accessibility and a shortcut, like Narrator, VoiceOver, and
    Orca.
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

## Distro Portability

- [ ] **Run on elogind distros** (`linux_distro.md`, "systemd")
  - The greeter's Sleep, Restart, and Shut down buttons run `systemctl
    suspend|reboot|poweroff` with no fallback (`crystal-greeter/src/daemon.rs`).
    Call logind's `Suspend`, `Reboot`, and `PowerOff` over D-Bus, which
    elogind also serves.
  - `crystal-admin lid` and `hibernate-delay` hard-code
    `/etc/systemd/logind.conf.d` and `/etc/systemd/sleep.conf.d` and reload
    logind with `systemctl kill`. Write to `/etc/elogind/...` when elogind
    runs, and reload it with `SIGHUP` without `systemctl`.
  - `crystal-greeter-greeter.pam` names only `pam_systemd.so`. Add an
    optional `pam_elogind.so` line so the login screen's session is
    registered under elogind too.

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
