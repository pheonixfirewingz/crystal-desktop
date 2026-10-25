# Crystal Desktop — Rust V1

Crystal is a GPL-3.0-or-later, Linux x86_64 Wayland desktop built with Rust
1.97.1 stable and Edition 2024. The full compositor runs through one shared
backend contract in a nested Hyprland window, a deterministic headless test
output, or directly on DRM/KMS. Rendering is software XRGB8888/ARGB8888.

Runtime dependencies are restricted to the standard library and the
GPL-compatible open-format crates `png`, `ttf-parser`, and `serde_json` (plus
the latter's required transitive dependencies). Crystal does not use
libwayland, Wayland Rust crates, wlroots, Smithay, libc/nix, graphics/input
libraries, GUI toolkits, async runtimes, or runtime protocol generation.

## Ordered delivery

1. OS boundary crate (`crystal-sys`, Linux backend plus LunaOS stub), protocol XML generator, headless backend, and
   deterministic renderer tests.
2. Outer Wayland client and blank, resizable nested `xdg_toplevel`.
3. Nested input, frame pacing, debug overlay, and frame capture.
4. Inner Wayland server and bounded SHM clients.
5. XDG windows, decorations, focus, resize, workspaces, clipboard, and popups.
6. Private shell protocol and separate `crystal-shell`.
7. Onyx, Lattice, and Refract.
8. Notifications and tray integrations.
9. Direct DRM/KMS and evdev backend.
10. VT recovery, performance, licensing, packaging, and release validation.

Nested and DRM outputs must be visually identical at equal virtual dimensions.
The compositor core may not branch on backend type. External compatibility is
limited to `wl_shm`; X11/XWayland, GPU rendering, dma-buf, multiple outputs,
touch, fractional scaling, and screen capture are outside V1.

