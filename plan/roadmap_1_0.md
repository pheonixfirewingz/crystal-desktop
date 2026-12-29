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
> Polkit, and a keyring. Updating and removing Flatpaks is Refract's job
> (Software Update), as for any other package.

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
  - Pick a free CRTC per output: `crtc_for` does not yet avoid one another
    output already uses.
- [ ] **Gaming & multi-GPU**
  - Variable refresh rate (VRR / FreeSync / G-Sync) per output.
  - Hybrid GPU (PRIME / Optimus): import buffers from the second GPU and
    launch apps on it ("Launch using dedicated GPU" in Start).

---

## Compositor

- [ ] **One poll set for clients (`crates/crystal-comp/src/inner/`)**
  - Every inner Wayland client, sandboxed ones included, is served on its
    own thread. Serve them all from the compositor's poll set, as
    `CLAUDE.md` asks ("One poll set, not a thread per object").
    Security-context listeners are already in the accept loop and capped.

---

## App Compatibility & Input

- [ ] **Touch, stylus & gestures**
  - Tablet pads (`zwp_tablet_pad_v2`: express keys, rings, strips, dials)
    and mapping a tablet to one output once there are several.
  - Three- and four-finger touchpad gestures for Crystal itself: workspace
    swipe and overview.
  - Touch gestures for the phone layout's home bar (today a touch there is
    the pointer).
  - An on-screen keyboard for touch, 2-in-1, and phone sessions
    (`zwp_virtual_keyboard_v1` / input-method).
  - `wp_drm_lease_device_v1` for VR headsets, once non-desktop outputs are
    driven.

---

## Accessibility

- [ ] **AT-SPI2 bridge for third-party apps**
  - `crystal-reader` is the only screen reader; Orca and other AT clients
    stay out. `crystal-session` forces `NO_AT_BRIDGE=1`, so GTK, Qt,
    Firefox, Chromium, and Electron apps export nothing and cannot be read.
    Let them export to a private accessibility bus that only Crystal's
    bridge can reach, and translate their AT-SPI2 trees into
    `crystal_a11y_v1` nodes.

---

## Crystal Linux

- [ ] **Updates on an image-based system**
  - Refract › Updates checks with `checkupdates` and lists packages. On
    Crystal Linux (`/usr/lib/crystal-linux/crystal-update-run`) show the
    installed and pending image versions (`/usr/lib/systemd/systemd-sysupdate list`), the
    last `crystal-update` run, and offer a restart. Hide package removal.
- [ ] **Disk recovery key in first-run setup**
  - Offer `crystal-secure-setup` (recovery key, optional TPM2 + PIN) in the
    login screen's first-run setup instead of leaving it to a terminal.
- [ ] **Verify rollback**
  - First-boot repart, TPM unlock, and A/B updates are verified in a VM and
    in a dual boot. Still untested: falling back to the previous version
    after three failed boots.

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
4. **Accessibility:** `crystal-reader` reads Crystal apps and a GTK and a Qt app;
   every shell surface works by keyboard alone.
5. **Workspace checks:** `cargo fmt`, `cargo test --workspace --all-targets`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `crystal-acceptance --audit-lock`, and the portability tests are green.
