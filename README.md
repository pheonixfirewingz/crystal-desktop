# Crystal Desktop

Crystal is a Linux Wayland desktop written in Rust and designed for laptops
first: energy efficiency is the top design priority, followed by low memory
use. An idle desktop makes zero wakeups. It does not use libwayland,
wlroots, Smithay, a GUI toolkit, or an async runtime; its only third-party
crates are `png`, `ttf-parser`, and `serde_json`.

**Status:** 0.7 alpha, a development build, not a release. Linux x86_64,
Rust 1.97.1 stable, Edition 2024.

It includes the compositor, the shell (taskbar, Start, Quick Settings,
notifications), a login manager, and four apps: Onyx (terminal), Lattice
(files), Refract (settings), and Beryl (notes).

## Design

Frosted glass everywhere, with colours that adapt to the wallpaper instead
of a light or dark mode. Windows 11 shapes with Hyprland behaviour: tiling
and floating windows, workspaces, and Hyprland's default keys. iOS-style
notifications, and a phone layout below 640 logical px. Crystal itself
stays under 128 MB on one 1080p screen.

The specs in `plan/` are the source of truth:

| Document | Covers |
|---|---|
| [`ui_design_spec.md`](plan/ui_design_spec.md) | Look, adaptive colour, shell, windows, notifications, phone layout, sessions and backends, Wayland protocols, efficiency budget |
| [`crystal_ui_framework.md`](plan/crystal_ui_framework.md) | `crystal-ui`, the app framework, and configuration |
| [`settings_design_spec.md`](plan/settings_design_spec.md) | Refract |
| [`lattice_design_spec.md`](plan/lattice_design_spec.md) | Lattice |
| [`onyx_design_spec.md`](plan/onyx_design_spec.md) | Onyx |
| [`tray_widgets_design_spec.md`](plan/tray_widgets_design_spec.md) | Quick Settings |
| [`accessibility_agent_spec.md`](plan/accessibility_agent_spec.md) | Accessibility tree, screen reader, and agent |
| [`linux_distro.md`](plan/linux_distro.md) | Host packages, services, installing, and the login manager |
| [`roadmap_1_0.md`](plan/roadmap_1_0.md) | Remaining work for 1.0 |
| [`PORTING.md`](crates/crystal-sys/PORTING.md) | The OS boundary and the LunaOS port |

`CLAUDE.md` lists the engineering rules.

## Build and run

```sh
cargo build --release --workspace
cargo run --release -p crystal-comp                    # drm from a VT, nested under Wayland
cargo run --release -p crystal-comp -- --backend drm   # needs the video and input groups
```

Useful switches:

```text
--backend auto|nested|drm|headless|offscreen
--renderer auto|vulkan|software    (DRM; offscreen is always Vulkan)
--drm-device PATH
--idle-blank SECONDS               (DRM; default 300, 0 disables)
--size WIDTHxHEIGHT | --fixed-size WIDTHxHEIGHT
--debug-overlay | --damage-overlay | --frame-stats
--trace-wayland=outer|inner|all
--no-blur | --no-animations
--capture FILE.ppm --exit-after-capture
--open start|quick-settings|centre | --open-desktop-menu
```

If the GPU shows no picture, force software rendering from a text console:
`echo software > ~/.local/state/crystal/renderer` (or
`CRYSTAL_RENDERER=software`).

## Install as a login session

```sh
session/install.sh             # personal install for greetd or another login manager
session/install.sh --greeter   # root-owned install with crystal-greeter
```

All modes, and what needs a root-owned install:
[`plan/linux_distro.md`](plan/linux_distro.md#installing-from-the-source-tree).

## Test

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p crystal-acceptance -- --audit-lock
cargo run -p crystal-acceptance
```

The acceptance suite needs a scale-1 Wayland host with DejaVu Sans and
DejaVu Sans Mono (CI uses a private headless Weston). It measures ten
seconds of idle wakeups and resident memory with every app open, checks
damage over a 60-frame window drag, and compares desktop captures at
1280×720, 1920×1080, and 390×844 with the committed goldens. `--list` shows
the scenarios, `--case NAME` runs one, `--update` refreshes the goldens,
and `--no-build` reuses built binaries.

## Licence

GPL-3.0-or-later. See `LICENSE`.
