# Crystal Desktop

Standalone GPL-3.0-or-later Rust workspace with its own `Cargo.toml`, lock
file, and toolchain. LunaOS carries it as the submodule
`os/userspace/crystal-desktop`; LunaOS rules (`cargo xtask`, no crates.io) do
not apply here.
Background, build, and run instructions: `README.md`.

## Priorities

1. Energy: an idle desktop makes zero wakeups.
2. Memory: every resident buffer must be needed.
3. Everything else.

The higher priority wins a trade-off. Say so in the change description.

## Rules

- Event loops block in `crystal_sys::poll::wait` on real descriptors. No
  sleep loops, short read timeouts, or `WouldBlock` retries.
- Timers only for real deadlines: clock minute, running animation,
  idle blank, restart backoff, capture delay. Otherwise wait with `None`.
- Cross-thread wakeups use `crystal_sys::poll::Waker` (eventfd).
- Draw only damage (`Canvas::set_clip`). Damage touching a live blur region
  grows by the blur's reach (`BlurCache::live_area`); the region is
  recomposed whole only when the cache does not hold it (new, moved, GPU).
- Render only after the previous frame completes, and never while blanked
  or on an inactive VT. Do not commit unchanged content.
- Sample status at most once a minute. Prefer inotify, D-Bus signals, and
  netlink.
- Animations must be disabled entirely by `animations = false` and
  `--no-animations`.
- Reap every child process.
- No full-frame allocations per frame. Fill shared memory in place
  (`shm::pixel_memfd`, `shm::Mapping`). Bound every cache and queue.
- One poll set, not a thread per object.
- Never `mmap` peer memory. Read client `wl_shm` pools with positioned I/O.
- No new third-party crates. The allowlist (`ttf-parser`, `serde_json`)
  is closed and enforced by `crystal-acceptance --audit-lock`. (`png` stays
  only as what `crystal-image`'s specification tests compare with.)
  Every picture format is decoded in-house in `crystal-image`, from the
  specifications in `references/image/`. The one exception is `crystal-sys`,
  the boundary to external code: RustCrypto crates (`crypto-bigint`, `sha2`,
  `hkdf`, `aes`, `cbc`, with their dependencies, listed in
  `SYS_ONLY_PACKAGES`) for the keyring's encrypted transfer session
  (`crystal_sys::secret_session`). The audit fails if any other crate
  depends on them; other crates use only crystal-sys's API.

## Crates

| Crate | Role |
|---|---|
| `crystal-sys` | The only OS boundary: Linux in `src/linux/`, LunaOS stubs in `src/luna/` |
| `crystal-comp` | Compositor: desktop core, inner Wayland server, nested/DRM/headless backends |
| `crystal-wayland`, `crystal-protocol-gen` | Wayland wire format and protocol code generation |
| `crystal-image` | Picture files for the whole desktop: PNG, JPEG, BMP, WebP, GIF, QOI, TIFF, ICO, Netpbm, SVG, JPEG XL |
| `crystal-renderer` | Software canvas, glass, shapes, fonts, drawing pictures |
| `crystal-ui` | App framework: Wayland client, D-Bus, widgets |
| `crystal-config` | Shared configuration |
| `crystal-shell` | Taskbar, Start, Quick Settings, notifications |
| `crystal-greeter` | Login manager: root daemon, login screen, first-run setup |
| `crystal-admin` | Root-owned helper behind Refract's administrator actions (`pkexec`) |
| `xdg-desktop-portal-crystal` | XDG Desktop Portal backend hosted in-process by `crystal-shell` (Settings, FileChooser, AppChooser, Print, Access, Notification, Inhibit, GlobalShortcuts, Background, Account, Wallpaper, Email, DynamicLauncher, Lockdown, Secret, OpenURI) |
| `crystal-onyx`, `crystal-lattice`, `crystal-refract`, `crystal-beryl` | Terminal, files, settings, notes |
| `crystal-opal` | Image viewer (PNG, JPEG, BMP, WebP, JPEG XL, SVG) |
| `crystal-quartz` | Task manager: processes, performance, startup apps, services |
| `crystal-reader` | Screen reader: the `crystal_a11y_consumer_v1` screen reader consumer, speech through speech-dispatcher or espeak-ng |
| `crystal-agent` | AI connection: MCP server over the accessibility tree, consent every session, started per session by the compositor |
| `crystal-atspi` | Private AT-SPI2 bus and bridge (`crystal_a11y_bridge_v1`): makes GTK, Qt, Chromium, Firefox, and Electron apps readable and operable under compositor policy, with no third-party AT access |
| `crystal-ime` | Input method (the only `zwp_input_method_v2` client): Fcitx5/IBus bridge, candidate popup, emoji and symbol picker |
| `crystal-capture` | The only program given screen pixels (`crystal_capture_v1`): prompt, screenshots, colour pick, recording, Screenshot/ScreenCast portal |
| `crystal-acceptance` | Goldens, lock audit, portability checks |

- New OS APIs: declare in `crystal-sys/src/lib.rs`, implement in `linux/`,
  stub in `luna/` with `luna_gap!`, add to the `parity` test, and document in
  `PORTING.md`. Other crates may not use `std::os`, `extern`, inline asm, or
  `unsafe` (the workspace denies `unsafe_code`; only `crystal-sys` allows it).
- CPU-specific code: only `crystal-sys` (`src/simd/`, `src/linux/arch/`), one
  file per CPU, chosen by build flags with no run-time CPU checks. Everything
  must also work without it: test with `RUSTFLAGS="--cfg crystal_portable"`.
- The compositor core never branches on the backend. Backend code goes
  behind `crystal_comp::desktop::Backend`.
- `crates/crystal-image/tests/` holds the specification tests. Whoever writes
  a decoder never writes or edits its tests: a separate agent does, from the
  specification and the public API alone, and changes one only when the
  specification says it is wrong. A failing test means the decoder is fixed.
- Widgets go in `crystal-ui`, never in an app. Colours come only from the
  adaptive theme tokens. There is no light or dark mode.
- Write framework code as the apps need it. Borrow no UI code.

## Design

The specs in `plan/` are the source of truth. Keep code and spec in step.

- `plan/design.md`: look, adaptive colours, windows, shell, Quick Settings,
  phone layout, menus, backends, protocols, budgets
- `plan/apps.md`: Onyx, Beryl, Opal, Lattice, and Refract
- `plan/framework.md`: `crystal-ui` and `crystal-config`
- `plan/accessibility.md`: the accessibility tree, screen reader, and agent
- `plan/linux_distro.md`: host packages and services Crystal needs or
  replaces, installing, the login manager, and Crystal Linux
- `plan/roadmap_1_0.md`: open work, hardware-blocked items, and live tests for 1.0 (finished items are deleted)

## Verify

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p crystal-acceptance -- --audit-lock
cargo run -p crystal-acceptance   # isolated scale-1 Wayland session
```

The target directory can be configured (inside a LunaOS checkout it is the
LunaOS top-level `target/`). Do not hard-code `target/debug`.

Idle check: in a nested session left alone,
`grep voluntary_ctxt_switches /proc/$(pgrep -n crystal-comp)/status` must not
grow over 10 s. The shell may wake once on the minute.
