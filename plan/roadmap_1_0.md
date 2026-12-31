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

All other buildable/testable 1.0 items are implemented and verified. Remaining
work is blocked on target hardware or requires live manual testing below.

- [ ] **Scroll by moving pixels:** when a list scrolls, move what the buffer
  already holds and draw only the strip that came into view (painting is 63 to
  88% of an app's CPU while scrolling). Started on `t3/wip-scroll-shift`, does
  not compile yet. Must match a full repaint in a randomised test, or be dropped.

---

## Blocked on Hardware / Physical Constraints

Cannot be implemented or verified without the target hardware:

- [ ] **Multi-monitor & docks** (`crates/crystal-comp/src/drm/mod.rs`)
  - Dual-monitor HDMI (hotplug, per-screen taskbars, Refract › Displays
    arrangement, mixed 100%/200% scaling, and per-display HDR10) works and is
    verified live; still needs live verification on DP/USB-C docks, MST hubs,
    CRTC-poor GPUs, and hotplug while blanked or on another VT.
  - Changing the main display on real hardware (offscreen it works): HDR and
    scale staying with each screen, touch on a panel that is not the main
    display, unplugging and reconnecting the main one.
  - Remaining multi-monitor features: banners on the focused screen,
    screenshots/capture of non-primary displays, saved profiles in
    Refract › Displays, window restore on reconnect, and lid-closed docked mode.
    Rotation and mirroring come after 1.0 (below).
- [ ] **Multi-GPU & VRR**
  - Variable refresh rate (VRR / FreeSync / G-Sync) per output.
  - Hybrid GPU (PRIME / Optimus): secondary GPU buffer import and "Launch using
    dedicated GPU" in Start.
- [ ] **Hardware-specific input & displays**
  - Tablet pads (`zwp_tablet_pad_v2`: express keys, rings, strips, dials) and
    per-output tablet mapping.
  - `wp_drm_lease_device_v1` for VR headsets.
  - Multi-vendor HDR display, touchscreen, and GPU verification (AMD, NVIDIA
    proprietary & NVK, additional HDR panels, Vulkan + software fallback; Intel
    i915 + PDM280UHD HDR10 PQ + YouTube HDR verified live).
- [ ] **ARM (aarch64): Raspberry Pi 5 Model B first, then phones.** Waiting for
  an SD card for the Pi, and for phone hardware. Do not start before then.
  - To start on the Pi: a 64-bit Linux with Vulkan drivers (Mesa `v3dv`) on the
    card, SSH access, Rust 1.97.1, and a clone of this repository. Get
    `cargo test -p crystal-sys` passing first, then the renderer, then a
    `--backend offscreen` session, and only then a real VT.
  - `crystal-sys` builds only on x86-64. Add `src/linux/arch/aarch64.rs`
    (numbers, `svc`, `ppoll`, `dup3`, `O_NOFOLLOW`) and fix unsigned `c_char`;
    `PORTING.md` lists every known difference.
  - NEON pixel vectors in `src/simd/`, timed on the Pi against the
    plain loops (`RUSTFLAGS="--cfg crystal_portable"`).
  - The Pi's split display and render nodes (`vc4`/`v3d`) with Vulkan and with
    the software renderer, 16 KiB pages, and idle power.
  - Then the phone: portrait panel at about 300%, touch only, power key and
    blanking, battery budget, modem and sensors through their D-Bus services,
    and the phone layout ([design.md](design.md)) driven by a finger.

---

## Needs Live / Manual Testing Later

Code is implemented and unit-tested, but requires a real VT/DRM session, VM, or
live devices to verify. Everything an isolated offscreen session can exercise
has been run there and removed from this list:

- [ ] **DRM / real VT:** input broker on a real VT, two `renderD128` descriptors
  instead of three, per-frame wakeups with a busy client (2 on main thread
  nested), suspend/resume, VT switching.
- [ ] **Greeter & auth:** non-blocking session start, typed user names ("Someone
  else…"), Polkit multi-prompt flow, rfkill-driven Wi-Fi toggle & `nmcli --ask`
  stdin password, JPEG/BMP wallpapers on the login screen.
- [ ] **Shell & apps:** recording and screen-share pacing, `wifi-slash` icon,
  Wi-Fi/Bluetooth devices connecting mid-scan, Lattice SFTP with custom
  `UserKnownHostsFile` (needs `sshfs`).
- [ ] **Screen reader, VoiceOver-style:** on a touchscreen, every gesture in
  [accessibility.md](accessibility.md) "VoiceOver-Style Navigation" (explore,
  double-tap, swipes, two-finger rotor turn, three-finger curtain); the cursor
  ring at 125%/150% scale and following a moved window; the item chooser on a
  non-US layout; the curtain over the lock screen.
- [ ] **AI connection & AT-SPI bridge:** a session from a root-owned install
  (`--greeter`) with a real MCP client (Claude Code, Claude Desktop); a click
  refused over a polkit prompt; Firefox through `crystal-atspi`.
- [ ] **Lattice drag and drop:** with a real mouse, to and from Firefox, and onto
  Places in the compact drawer.
- [ ] **Crystal Linux & Flatpak:** A/B rollback after 3 failed boots; Bazaar +
  Flathub smoke suite (GTK4, Qt6, Electron, X11 Flatpaks: file chooser, URLs,
  screen sharing, Polkit, keyring persistence, theme sync).

## Found in Live Testing

- [ ] **Images dragged out of a web page:** Lattice and the desktop take only
  `file://` items, so a picture dropped from a browser is ignored without a word.
  Take the image data the browser offers, or show the drop as refused.

## After 1.0

Decided: small things that do not hold up 1.0. Do not start them before it.

- **Display rotation:** portrait and upside-down screens.
- **Display mirroring:** duplicating one screen on another, and showing the
  desktop on only one of the connected screens.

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
