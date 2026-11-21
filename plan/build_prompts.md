# Crystal — Build Prompts

Copy-paste prompts for building Crystal's new design in this repository,
one step at a time, with a coding agent. Run them **in order**: each step
builds on the framework the previous steps added. Paste the **shared
preamble** at the top of every prompt.

Nothing is borrowed. There is no GUI toolkit, layout engine, icon library,
SVG renderer, or widget crate. The framework (`crystal-ui`, see
`crystal_ui_framework.md`) grows with the apps: every widget an app needs
is added to `crystal-ui`, not to the app.

| # | Step | Main crates |
|---|---|---|
| 1 | Renderer: path filler, glass tint, text runs, bounded glyph cache | crystal-renderer |
| 2 | Adaptive look: measure, derive, broadcast; six wallpapers | crystal-renderer, crystal-comp, crystal-config, crystal-shell |
| 3 | crystal-ui core: loop, tree, layout, events, text, icons | crystal-ui |
| 4 | Window manager: tiling, floating, workspaces 1–9, keys, window glass | crystal-comp |
| 5 | Shell: taskbar, Start, Quick Settings | crystal-shell, crystal-ui, crystal-comp |
| 6 | Notifications: banner and centre | crystal-shell, crystal-ui |
| 7 | Phone layout: status strip, home bar, switcher | crystal-comp, crystal-shell, crystal-ui |
| 8 | Onyx on crystal-ui | crystal-onyx, crystal-ui |
| 9 | Menus and overlays | crystal-ui, crystal-shell |
| 10 | Lattice on crystal-ui (files, tabs, desktop mode) | crystal-lattice, crystal-ui, crystal-sys |
| 11 | Refract on crystal-ui (21 pages, iOS phone layout) | crystal-refract, crystal-ui, crystal-sys |
| 12 | Beryl, the notes app | crystal-beryl (new), crystal-ui, crystal-shell |
| 13 | Acceptance: idle, memory, goldens, contrast, damage | crystal-acceptance, crystal-comp |

---

## Starting point

The steps change code that already runs. This is what exists today, so a
prompt says "replace" or "extend", never "create", for these pieces.

| Crate | Today | Replaced or extended in |
|---|---|---|
| `crystal-renderer` | `Canvas` (fill, blend, gradient, `rounded_fill`, `rounded_border`, `shadow`, blits, `blit_scaled_rounded`, damage clip), `scale_pixels`, `BlurCache`; `glass.rs` (¼-scale box blur, saturation, `glass_rim`, `GLASS_ALPHA`); `shape.rs` (SDF `circle`/`line`/`arc`/`polygon` and an `icon` module: status icons, window controls, Start logo, cursor); `font.rs` (`SoftwareFont`, 16-sample supersampled glyphs, kerning, **bounded** glyph cache, Geist/JetBrains Mono fallback, `layout_mono_grid`); adaptive `Tokens` (including `ansi_palette` and `window_onyx`) and the spec's geometry constants (desktop chrome + phone status strip, 56px/22px dock, home bar, switcher cards, and `PHONE_MAX_WIDTH = 640`), the Crystal logo | 1, 2, 4, 5, 7 |
| `crystal-comp` | `desktop.rs` (`DesktopState`, layers, decorations, home bar, snapshot switcher composition, `set_light_theme`, `Backend`, headless backend), `wm.rs` (tiling/floating layout, workspaces 1–9, phone single-app mode), `phone.rs` (home bar gestures and snapshot app switcher), `inner.rs` (the inner Wayland server: protocol and input plumbing, keys, `crystal_shell_v1` with `state.phone` and `set_active_panel`, `crystal_theme_v1` v2 `layout`), `nested.rs`, `drm/` | 2, 4, 5, 7 |
| `crystal-ui` | `client.rs` (multi-surface `WaylandRuntime`: xdg toplevels and popups, trusted-shell surfaces, `crystal_shell_v1` requests and events, `crystal_theme_v1` v2 `layout`, one-shot buffers, opacity, clipboard), the `App` trait and run loop (`init`, `on_configure`, `on_key`, `on_clipboard`, `on_protocol`, `on_buffer_press`, sources, deadlines, content-fitted shell surfaces, compositor-driven `Breakpoint`, `set_clipboard` / `request_clipboard`), retained tree with node-level interactions (click, right/middle click, 2D pointer down/drag/up, secondary/long-press-at, wheel, axis-aware drag), layout, text (`mono_cell_size`), icons, `pulse` (PulseAudio sink control and subscription), `dbus`. Widgets: Label, Icon, Button, IconButton, Chip, Divider, Slider, Badge, SearchField, Diagram, Logo, Indicator, Avatar, Tabs (`TabStyle::Pill` floating glass pills), auto-hiding overlay Scrollbar, `CustomWidget` (per-rect `CustomDiff::Damage`), pressable `PanelBox` styles (`GlassPill`, `WidgetGlass::Onyx`), and builders for the popover, menu rows, toggle tiles, slider rows, radio cards, tile grid, list rows, taskbar items, and phone status strip | 6 onward |
| `crystal-shell` | one `crystal_ui::App`: desktop taskbar & phone 56px dock + 36px status strip (`taskbar.rs`), Start with search and recent files (`start.rs`, `recent.rs`), Quick Settings (`quick.rs`), power/app/desktop menus (`menu.rs`), the top-centre notification banner and the notification centre (`notify.rs`, history 50), event-driven status (`status.rs`: uevents, PulseAudio subscription, minute sampling for network), procedural wallpapers (`wallpaper.rs`), app discovery (`apps.rs`) | 6, 7, 9 |
| `crystal-config` | schema v1: `accent`, `wallpaper`, `blur`, `animations`, `keyboard_layout`, the Quick Settings state shared with Refract (`wifi`, `bluetooth`, `do_not_disturb`, `power_saver`, `volume`, `brightness`), the notification settings (`banner_seconds`, `muted_apps`), `taskbar_pins`, and program `runners` | 11 |
| `crystal-sys` | fd, fs, unix sockets, shm, poll + `Waker`, pipe, process, signal, drm, input, vt, pty, `watch::DirectoryWatcher` (inotify), `uevent::UeventSocket` (netlink kernel uevents), time. No backlight write or radio (rfkill) API yet | 10, 11 |
| `crystal-onyx` | on `crystal-ui`: terminal grid `CustomWidget` rendered in Geist Mono with adaptive ANSI palette, accent block cursor, and per-row damage; `GlassKind::Onyx` terminal glass; floating glass pill tabs hidden with 1 tab (`Ctrl+Shift+T`, middle-click close); auto-hiding overlay scrollbar; 10,000-line bounded scrollback; find (`Ctrl+Shift+F`), selection/clipboard, and `xdg_popup` context menu; PTY I/O via `App::sources()` | 9 (menu spec polish), 13 |
| `crystal-lattice`, `crystal-refract` | working apps drawn with `crystal_ui::client::Canvas` (bitmap text, literal colors). Lattice has tabs and freedesktop Trash; Refract also has an atomic command-line config editor | 10, 11 |
| `crystal-protocol-gen` | a small parser for Wayland protocol XML (interfaces, opcodes, fd counts). Nothing generates code from it today; the private protocol is hand-written in `inner.rs` | 2 |
| `crystal-acceptance` | nested-frame goldens at 800×450 and 1280×720, `--audit-lock`, portability checks | 13 |

---

## Per-app budgets

Resident memory per process, excluding the app's own window buffers
(width × height × 4 bytes × 2 per window):

| Process | Budget |
|---|---|
| crystal-comp + crystal-shell | within the spec ceiling (≈ 53 MB estimated at 1080p, 128 MB ceiling) |
| Onyx (one tab, 10,000-line scrollback) | 12 MB |
| Lattice (1,000-entry folder) | 16 MB |
| Refract | 12 MB |
| Beryl (1 MB file) | 10 MB |
