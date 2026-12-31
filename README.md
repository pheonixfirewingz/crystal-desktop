# Crystal Desktop 0.8.0-alpha

Crystal is a portable, self-contained Wayland desktop environment built so
hobbyist and custom operating systems can ship a modern, user-friendly GUI
from a single codebase — instead of rebuilding a desktop stack from scratch or
leaving users in a terminal. Linux is its development and testing ground (with
Crystal Linux, an immutable Arch-based image in [`distro/`](distro/README.md),
to showcase it, much like KDE and GNOME ship their own), while all
OS-specific code lives behind `crystal-sys` so porting to another OS only means implementing that boundary (see
[`PORTING.md`](crates/crystal-sys/PORTING.md)).

It is designed around battery life and low memory use: when nothing is
happening it sits idle with zero wakeups and stays under 128 MB on a 1080p
display. Everything is built in-house without libwayland, wlroots, Smithay, a
GUI toolkit, or an async runtime — the only third-party dependencies are `png`,
`ttf-parser`, and `serde_json`. The one exception is Opal, the image viewer,
which uses `image-webp`, `jxl-oxide`, and `resvg` for WebP, JPEG XL, and SVG
(its JPEG and BMP decoders are Crystal's own). `crystal-sys`, the OS
boundary, also uses RustCrypto crates for the keyring's encrypted
session, behind its own API.

Out of the box you get the compositor (Vulkan and software renderers,
multi-monitor hotplug, per-display scaling, per-display HDR10/BT.2100 PQ with
HDR-aware Night Light and native GPU HDR wallpapers), the shell (per-screen
taskbars, Start, Quick Settings, notifications, and XDG portals), a login
manager (`crystal-greeter`), an input method (`crystal-ime`), screen capture
(`crystal-capture`), a full accessibility stack (`crystal-reader` VoiceOver-style
screen reader, `crystal-agent` consented MCP server, and `crystal-atspi` private
AT-SPI2 bridge), and the core apps: Onyx (terminal), Lattice (files), Refract
(settings), Beryl (notes), Opal (pictures), and Quartz (task manager).

## Design

The look is frosted glass with colours pulled from your wallpaper instead of a
fixed light or dark theme. Windows borrow Windows 11's geometry with Hyprland's
tiling, floating, workspaces, and default keybindings, paired with iOS-style
notifications and a compact phone layout below 640 logical px.

All design specs live in `plan/`:

| Document | Covers |
|---|---|
| [`design.md`](plan/design.md) | Look, adaptive colour, shell, Quick Settings & Usage, windows, notifications, phone layout, backends, input, Wayland protocols, efficiency budgets |
| [`apps.md`](plan/apps.md) | Onyx, Beryl, Opal, Lattice, and Refract |
| [`framework.md`](plan/framework.md) | `crystal-ui`, the app framework, and `crystal-config` |
| [`accessibility.md`](plan/accessibility.md) | Accessibility tree, threat model, screen reader, AI connection (MCP), and private AT-SPI2 bridge |
| [`linux_distro.md`](plan/linux_distro.md) | Host packages, services, installing, the login manager, and Crystal Linux |
| [`roadmap_1_0.md`](plan/roadmap_1_0.md) | Remaining work, hardware-blocked items, and live tests for 1.0 |
| [`PORTING.md`](crates/crystal-sys/PORTING.md) | The OS boundary and porting to another OS |

Engineering rules are in `CLAUDE.md`.

## Build and run

Needs Linux x86_64 (ARM is planned) and Rust 1.97.1 stable (Edition 2024).

```sh
cargo build --release --workspace
cargo run --release -p crystal-comp                    # DRM from a VT, or nested under Wayland
cargo run --release -p crystal-comp -- --backend drm   # needs the seat's DRM and input devices
```

Common flags:

```text
--backend auto|nested|drm|headless|offscreen
--renderer auto|vulkan|software    (DRM; offscreen is always Vulkan)
--drm-device PATH
--idle-blank SECONDS               (DRM; default 300, 0 disables)
--size WIDTHxHEIGHT | --fixed-size WIDTHxHEIGHT
--debug-overlay | --damage-overlay | --frame-stats
--trace-wayland=outer|inner|all
--no-blur | --no-animations | --no-xwayland
--capture FILE.ppm --exit-after-capture
--open start|quick-settings|centre | --open-desktop-menu
```

If a GPU gives you a blank screen, switch back to software rendering from a VT
with `echo software > ~/.local/state/crystal/renderer` (or set
`CRYSTAL_RENDERER=software`).

## Install as a login session

```sh
session/install.sh             # personal install, for any login manager
session/install.sh --greeter   # system install with crystal-greeter
```

See [`plan/linux_distro.md`](plan/linux_distro.md#installer--files)
for all install modes and which features require a root-owned install.

## Test

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p crystal-acceptance -- --audit-lock
cargo run -p crystal-acceptance
```

The acceptance suite expects a scale-1 Wayland host with DejaVu Sans and
DejaVu Sans Mono (CI runs a private headless Weston). It checks idle wakeups
and memory over ten seconds with every app open, verifies damage during a
60-frame drag, and diffs captures at 1280×720, 1920×1080, and 390×844 against
the goldens. Useful flags: `--list`, `--case NAME`, `--update`, and
`--no-build`.

## Licence

GPL-3.0-or-later. See `LICENSE`.
