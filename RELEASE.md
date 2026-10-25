# Crystal nested V1 release

Crystal nested V1 is the development release of the complete Crystal desktop
inside a normal resizable Hyprland Wayland window. It is GPL-3.0-or-later,
targets Linux x86_64, Rust 1.97.1 stable, and Edition 2024.

## Build and launch

```sh
cargo build --workspace
cargo run -p crystal-comp -- --backend nested
```

The host display is captured before Crystal creates its separate inner display,
so shell and application children cannot recursively connect as the outer
compositor. The last non-fixed development size is stored under
`$XDG_STATE_HOME/crystal/nested-size` (or `~/.local/state/crystal/nested-size`).

Useful development switches include:

```text
--fixed-size WIDTHxHEIGHT
--debug-overlay
--damage-overlay
--trace-wayland=outer|inner|all
--no-blur
--no-animations
--capture FILE.ppm --exit-after-capture
```

Trace output contains protocol metadata only. It never logs clipboard payloads,
client pixels, or notification contents. PPM capture writes Crystal's internal
virtual output; it is not a host-desktop screenshot.

## Release verification

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p crystal-acceptance -- --audit-lock
target/debug/crystal-acceptance --no-build
```

The acceptance runner compares twelve 800×450 internal framebuffers, including
dark and light palettes, launcher, notifications, debug overlay, desktop menu,
tray popup, no-blur rendering, Refract, Lattice, and Onyx. It requires a live
Hyprland/Wayland session but never captures the host desktop.

## V1 compatibility boundary

External clients must use `wl_shm`. XWayland, GPU rendering, dma-buf, multiple
outputs, touch/tablet input, fractional scaling, screen capture, and remote
desktop are outside this release. Direct DRM/KMS, evdev, and VT recovery remain
the separate hardware milestone after nested V1; they are not claimed by this
release.
