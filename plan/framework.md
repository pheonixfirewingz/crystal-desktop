# crystal-ui — Application Framework Reference

`crystal-ui` is the shared UI framework for Crystal's apps (Onyx, Lattice, Refract, Beryl, Opal, Quartz) and shell, written from scratch on its own Wayland client (`client.rs`) and `crystal-renderer`. Widgets live in `crystal-ui` (never in apps) and are built as apps need them. Visual rules and budgets live in `design.md`; app details in `apps.md`; accessibility contract in `accessibility.md`; energy, memory, and crate-allowlist rules in `CLAUDE.md`.

## Core invariants

- **Zero idle work:** Redraws occur only on input, state change, or an active animation.
- **Damage-only painting:** Dirty widgets repaint only dirty rects; `crystal_renderer::DamageList` merges rects only when overlapping or sharing a full edge (never adding undamaged pixels), collapsing to the bounding rect past 16 rects.
- **Scrolling moves pixels (`scroll_shift.rs`):** `Scroll` offsets land on whole physical pixels. A scrolled frame moves the view's pixels in the buffer and draws only the strip that came into view, what stays in place (thumb, corners, anything floating over it), and what changed. Needs the last frame in the buffer and one flat colour behind the view; otherwise it draws all of it. A randomised test compares every frame with a full one. An app whose view does not depend on the offset returns `Redraw::None` from `on_scroll_position` (Lattice, until other rows show). The compositor is told the move too (`crystal_scroll_v1`), so neither side copies the window.
  - A leaf that scrolls its own content says so with `CustomDiff::Moved` (the text editor's rows, Onyx's screen, a dragged picture): physical-pixel area and distance, and what to draw again. One move per frame; a second one draws the area in full.
- **Bounded memory:** One retained widget tree per window, no per-frame allocation, bounded glyph/icon/thumbnail caches.
- **One look, one tree:** Adaptive tokens apply automatically; widgets adapt at the 640 logical px `Breakpoint::Compact`.

## Crate layout (`crates/crystal-ui/src/`)

| Path | Responsibility |
|---|---|
| `lib.rs` | `App` trait, surfaces, run entry points (`run_with_options`, `run_without_surface`) |
| `event_loop.rs`, `config.rs` | One `Runner` per app (one method/phase); session configuration followed by runner |
| `client.rs`, `outputs.rs`, `gpu.rs` | Wayland client (one connection, many surfaces); `wl_output`/`zxdg_output_v1` multi-display tracking; optional Vulkan/dma-buf `GpuSurface` |
| `geom.rs`, `tree.rs` | `Rect`/`Size`/`Insets` & scale; retained widget tree, stable `WidgetId`, dirty flags |
| `layout.rs`, `event.rs` | Containers (`Row`/`Column`/`Grid`/`Stack`/`Scroll`), measure + arrange; pointer/key/focus/long-press/double-click |
| `text.rs`, `icon.rs` | Shaping/wrapping/selection/editing; Font Awesome SVG subset → cached alpha masks |
| `anim.rs`, `theme.rs` | Deadline-driven animations; `crystal_theme_v1` → adaptive tokens (derivation in `crystal-renderer`) |
| `thumbs.rs`, `a11y.rs` | Shared freedesktop thumbnail cache (MD5 URI, sandboxed thumbnailers, hard bounds); semantics & a11y export |
| `widgets/` | One file per widget family |
| `dnd.rs`, `format.rs`, `task.rs` | `text/uri-list` DnD + URI/shell quoting; byte sizes/natural sort; short-lived worker threads |
| `apps.rs`, `appicon.rs`, `autostart.rs`, `runner.rs` | Installed desktop entries (incl. Chromium web-a11y launch detection), icon-theme logos, XDG autostart, program runners |
| `userdirs.rs`, `wallpaper.rs`, `sound.rs` | XDG user dirs, built-in wallpapers, event sounds |
| `dbus.rs`, `dbus/` | Single D-Bus wire connection (`dbus/bus.rs`) and wire codec (`dbus::wire` for `crystal-atspi`), notification service, system clients (BlueZ, NM, power, logind) |
| `pulse.rs`, `pipewire.rs`, `ipp.rs` | PulseAudio native client, PipeWire native client, IPP client for CUPS |

`crystal-renderer` owns drawing primitives only (AA paths, icon masks, text runs). Only `crystal-sys` touches the OS.

## Run loop & `App` trait

The runner blocks in `crystal_sys::poll::wait` on the Wayland socket, `App::sources()` (PTY, inotify, netlink, etc.), theme updates, and the earliest deadline (animations, banner/long-press timers, focused caret blink, app deadlines; `None` when idle). Painting waits for the compositor's frame callback, so hidden or unchanged windows draw nothing.

- **24 frames per second:** every surface draws at most 24 times a second and the process sleeps in between, whatever drives it (animation, scrolling, typing, client data). The first change after a pause draws at once. Animations keep their real duration and skip frames. While only pointer movement or scrolling arrives, the Wayland socket is left unread until the next frame slot, so a fast mouse costs one wakeup per frame. `CRYSTAL_APP_FPS=1..1000` lifts the limit for measuring only. The compositor (pointer, window motion) keeps the display's rate. Data on an app's own source (terminal output) waits for the frame slot too, so a frame builds the view once; only input builds it early.
- **Flat areas are written once:** a frame's clear and large flat fills stay pending until something draws over them (`crystal_renderer::Canvas::draw_over`), so stacked layers cost one write per pixel.

Both `run_with_options` and `run_without_surface` (for on-demand daemons such as `crystal-ime`) call `crystal_sys::process::return_large_allocations`.

```rust
pub trait App {
    type Msg;
    fn view(&self, cx: &mut ViewCx<Self::Msg>) -> Node;  // runs only on change; diffed by WidgetId
    fn update(&mut self, msg: Self::Msg, cx: &mut UpdateCx) -> Redraw;
    fn sources(&self) -> SourceSet<'_>;
    fn on_config(&mut self, config: &Settings, cx: &mut UpdateCx) -> Redraw;
    fn on_config_error(&mut self, error: &ConfigError, cx: &mut UpdateCx) -> Redraw;
    fn accepts_files(&self) -> bool;                     // default false
    fn on_files(&mut self, paths: Vec<PathBuf>, cx: &mut UpdateCx) -> Redraw;
    fn on_outputs(&mut self, outputs: &[OutputInfo], cx: &mut UpdateCx) -> Redraw; // every screen, main first
    // Also defaulted: on_drag_*/on_drop (custom DnD, e.g. Lattice), text_entry, on_preedit, on_input_method
}
```

### Runner responsibilities

- **Configuration:** Passing `config::Settings` (`Settings::open()`) in `RunOptions::config` makes the runner watch the file, reload live, and apply shared prefs (text size, bold text, reduced transparency, double-click time, motion policy) to all current and future surfaces.
  - `on_config` fires after `init` and on any diffing reload, recovered damaged file, or `Settings::save`/`reload` via any clone (observed right after the current callback without waiting for inotify).
  - Parse errors fire `on_config_error` and retain the last valid config (`Settings::file_is_valid`). Clones share one store and `Arc<Config>`. Omitting `RunOptions::config` (greeter, capture, tests) reads no file.
- **Motion:** `config::animations_disabled()` is the sole reader of `CRYSTAL_DISABLE_ANIMATIONS` and `--no-animations`. `config::motion_policy` / `Settings::motion_policy` combines it with `animations` and power saver. Motion off disables caret blink.
- **Caret blink:** Ticked by the runner on the last `set_focus(true)` field for 10 s after input, then held solid; no deadline when unfocused or motion off.
- **Screens:** The runner binds every `wl_output` with its `zxdg_output_v1` (at most 16) and calls `on_outputs` whenever one comes, goes, or finishes a change (`done`): connector, model, mode and refresh, millimetres, logical position and size, so scale. `widgets::Arrangement` draws them as numbered tiles at a fixed 320×180; the app drags with `ArrangementView` (one view per drag) or selects with `1`–`9` and nudges with `Shift+Arrows`, snapping via `snap` (beside a neighbour, sharing at least 64 units of edge, covering none).
- **Dropped files:** When `accepts_files()` is true, the runner accepts `text/uri-list`, paints an accent border on a permanent wrapper panel around the primary view (hover repaints only the border), and delivers paths to `on_files`.

## GPU content

CPU SHM is the default for widgets (lower energy for sparse damage, zero driver memory). Video, 3D, and games use `crystal_ui::gpu::GpuSurface`:

- Opens Vulkan (`crystal_sys::gpu::Device`) on the compositor's render node from `WaylandRuntime::gpu_target` (`zwp_linux_dmabuf_v1` feedback).
- Double-buffers dma-buf images; draws via `crystal_sys::gpu::Frame`; `present` submits with a fence attached so the compositor samples in place and GPU-waits without blocking the app.
- `RuntimeEvent::BufferReleased` paces frames (draws nothing while both buffers are held).
- Falls back to SHM when `GpuSurface::new` fails (software compositor / no `gpu_target`).

No raw Vulkan/GL handles exist outside `crystal-sys`; external apps (Firefox, mpv, games) use standard EGL/Vulkan WSI. Minimal example: `crates/crystal-ui/examples/gpu_demo.rs`.

## Adaptive theme & glass

- Compositor broadcasts `crystal_theme_v1.tokens(side, k, wallpaper_luma, accent, flags)`.
- `theme.rs` derives all tokens per `design.md` ("Adaptive look"): side text colors, glass tints with `k`, card/reading-layer shades from backdrop brightness `B`, and solid fallbacks when blur is off. Widgets never hard-code colors; theme updates dirty the tree once.
- Translucent regions (frame, title bar, sidebar, page) are declared via `crystal_glass_v1.set_regions`. The compositor blurs behind them from its ¼-scale cache on damage; apps only tint over transparent pixels.

## Layout

- Logical pixels, converted to physical at paint time in whole and quarter steps only.
- Containers: `Row`, `Column` (gap, padding, align, justify, grow), `Grid` (fixed columns or auto-fill with min width), `Stack` (overlay), `Scroll` (one axis).
- Builders: `Node::row`/`Node::column` for defaults; `Row::new(children).with_gap(8.0)….node()` (or `Column`) for custom props.
- `Markup` (screenshot editor): part of an image scaled to the node with strokes and boxes over it. It samples the image straight into the damage and keeps no scaled copy; a longer stroke repaints only its new end.
- Two-pass `measure(constraints) -> Size` → `arrange(rect)`, cached per node and invalidated only on dirty nodes and their ancestors.
- `Breakpoint::Compact` activates below 640 logical px.

## Text & scaling

- **Fonts:** Geist and Geist Mono via allowlisted `ttf-parser`. Fallbacks open lazily on missing glyphs: known paths → filename lookup under font dirs (one bounded scan on miss) → up to 64 discovered Noto Sans script faces (everyday scripts first).
  - CJK `.ttc` picks locale region (`SC`, `TC`, `HK`, `KR`, `JP`). Non-system fonts are read, not `mmap`ed (avoids faults on in-place rewrite).
  - Rasterized by `crystal-renderer` into a 2 MB glyph atlas.
- **Layout:** Shaped, BiDi-ordered runs with kerning, word wrap (keeps interior spaces/tabs, drops break whitespace), line clamp, grapheme-boundary ellipsis/long-word breaks (binary search), and `tnum` tabular digits where present. Pre-layout sizing (menus, tooltips) uses `text::view_text_width`.
- **Editors (`TextField`, `TextArea`):** Carets and selections follow `FontMeasure::caret_stops` (one per grapheme, RTL/complex-script safe); line-number gutter counts from a cached anchor; clipboard via `crystal_ui::client`; word/line motion; 100-edit undo.
  - Wrapped rows are kept (256, by where they start), so scrolling and typing wrap only new or changed text; an edit repaints only the rows it changed.
  - `TextField::password` keeps no undo, rejects IME composition even while shown, zeroes freed buffers, and moves into `SecretString` via `take_secret` without copying.
  - `node_with(fn(EditorPointer) -> Msg)` wires press/drag (and wheel for multi-line).
  - `FieldBox` draws the single-line frame (`Window2` fill, `Edge`→`Accent` focus border, optional leading icon, placeholder; used by `prompt_field`).
- **200% scaling & contrast:** Refract › Accessibility scales type tokens up to 200% (WCAG 1.4.4) and toggles bold text.
  - Text-bound fixed controls scale by `text::control_scale()` (1..=2) — sidebar rows/icons (`category`, Lattice places), sidebar search fields, notification centre `✕` buttons; sidebars widen by `settings::sidebar_width` (1.6× at 200%).
  - `contrast` (`Tokens::high_contrast`) makes all surfaces solid (including Onyx), promotes secondary text to body and hints to old secondary, and boosts edges to 3:1 (default tokens already meet 4.5:1 on solid `window`/`window 2`).

## Icons

- ~40 Font Awesome Free 6 Solid (CC BY 4.0) glyphs as SVG path data in `crates/crystal-ui/icons/`.
- `icon.rs` parses the FA SVG subset (`M, L, H, V, C, S, Q, T, A, Z`, abs/rel), flattens curves, and fills (non-zero winding) via `crystal-renderer` into AA alpha masks cached per `(glyph, pixel_size)` with a 1 MB LRU cap, tinted with a token color at draw time.
- Window controls (minimize, maximize, close) are 1.4 px direct line glyphs.

## Thumbnails (`thumbs.rs`)

- Freedesktop Thumbnail Managing Standard under `$XDG_CACHE_HOME/thumbnails/` (`normal/`, `large/`, `fail/crystal/`), shared by Lattice, `FileChooser`, `xdg-desktop-portal-crystal`, Opal, Beryl, and Refract. Keyed by in-house RFC 1321 MD5 of `file://` URIs, validated via `Thumb::MTime`; dirs `0700`, files `0600`.
- Missing thumbnails build on one short-lived worker thread (exits when empty → zero idle wakeups), ordered from visible files outward:
  - formats `crystal-image` reads scale in-house; other formats run `/usr/share/thumbnailers` in `bubblewrap` (no network, no home, read-only `/usr`, single input file, private `/tmp`), or resource-limited on trusted home files if `bubblewrap` is absent.
  - Children are killed after 10 s or on cancellation and always reaped.
- Decoded RGBA buffers are bounded by `ThumbBudget` (entry count + bytes): **128 entries / 4 MiB** default (Lattice), **32 entries / 1 MiB** in `FileChooser` (portal, Opal, Beryl, Refract). Out-of-window entries evict LRU; leaving a folder frees all buffers and cancels the worker.

## Widgets

| Family | Widgets | First needed by |
|---|---|---|
| Basics | Label, Icon, Button, IconButton, Chip, Divider | Onyx |
| Containers | Group (bubble), Row (label/value/control), Footnote, Card, Hero | Refract |
| Inputs | Switch, Slider, Select (popup), Segmented, RadioCards, TextField, TextArea, Swatches | Refract, Beryl |
| Data | Grid view, List view, SubGroup header (collapsible), Gauge, UsageBar, SegmentedBar, SignalBars | Lattice, Refract |
| Navigation | Sidebar, Toolbar (back/forward, title), Breadcrumb, Tabs (pills/attached) + `TabSet`, Drawer, PushStack | Lattice, Refract |
| Find | `FindBar` (query, `n / m`, prev/next/close, optional replace row) | Beryl, Onyx |
| Overlays | ContextMenu (strip + rows + flyouts), ActionSheet, Popover, Dialog (Properties), Tooltip, Toast/OSD | Lattice |
| Choosers | `FileChooser` (Places, breadcrumb, filtered thumbnail list, preview; worker threads polled via `FileChooser::source`), Thumbnail | Refract |
| Feedback | Focus ring, auto-hiding scroll bars, pressed/hover states | all |

### Menus, tabs, find & navigation

- **Menus:** Single model — `MenuSpec { title, subtitle, icon, strip, items }`, `Item::{Action, Sub, Separator}`, `Action { label, icon, shortcut, checked, disabled, danger, in_strip, msg }`.
  - Desktop renders `ContextMenu` (strip actions never repeated as rows, flyouts); compact renders bottom `ActionSheet` (header, strip, grouped rows, Cancel, pushable submenus).
  - Long-press (480 ms, 8 px slop) opens compact mode and swallows the trailing tap.
  - `MenuState` runs as an overlay (`MenuEvent` → `MenuResult`), stays in window bounds, and scrolls if taller than the window.
  - Floating glass clears underlying window pixels before tinting so the compositor blurs the backdrop (solid `glass strong`, no clear when blur is off).
- **Tabs (`TabSet<T>`):** Holds `1..=limit` tabs, active + hovered index, derefs to a slice; `open`/`close` preserve active and clear hover (last-tab close is app policy: Onyx quits, Beryl opens scratch, Lattice keeps). `switch_key` maps `Ctrl+Tab`/`Ctrl+PageDown` and `Ctrl+Shift+Tab`/`Ctrl+PageUp`. Rendered with `Tabs`.
- **Find (`FindBar<M>`):** Owns query/replace `TextField`s, match-case, wrap-around `n / m` over app-supplied matches `M`; `FindBar::key` handles Esc, Enter/Shift+Enter, replace Enter, Tab; `FindBar::view` supports `inline` glass mode (Onyx).
- **Responsive navigation:**

| Desktop | Compact (< 640 px) |
|---|---|
| Sidebar + content (Lattice, Refract) | Drawer (Lattice) or PushStack list → detail (Refract) |
| Toolbar back/forward history | iOS-style back button to list |
| Right-click `ContextMenu` | Long-press `ActionSheet` |
| Double-click to open | Single tap to open |

## Configuration (`crystal-config`)

Owns schema-v1 `$XDG_CONFIG_HOME/crystal/config.json`: theme, accent, wallpaper (and `wallpaper_schedule`), blur, animations, jelly windows, keyboard layout, Quick Settings state, `banner_seconds`, `muted_apps`, `taskbar_pins` (app ids or absolute paths), `runners`, `accessibility`, `assistant` (AI connection policy), and preferences (including per-display `display_position:<connector>`, `display_scale:<connector>`, `hdr:<connector>`, and `hdr_sdr_white`).

- Atomic writes: same-dir temp file → `fsync` → rename → parent-dir `fsync`.
- Readers watch via inotify and reload live; malformed edits keep the last valid config and raise a config-error notification.
- `crystal-refract` CLI flags mutate the same store for scripts/tests (e.g., `--accent '#00d4ff' --blur 12`, `--banner-seconds 8`, `--notifications crystal.onyx off`, `--night-light on`).
- `runners` (`crystal_ui::runner`, used by Lattice and taskbar): `{ "name": "Wine", "extensions": ["exe", "msi"], "command": ["wine", "%f"] }` (`%f` replaced with path or appended if absent).

## Animation

- Only motions in `design.md`'s motion table, using one ease-out curve; each animation schedules a poll deadline and the loop sleeps once the last ends.
- `reduce_motion`, power saver, `animations = false`, `CRYSTAL_DISABLE_ANIMATIONS`, and `--no-animations` zero all durations via the runner.

## Input, IME & accessibility

- **Keyboard & focus:** All interactive widgets are focusable with a 2 px accent ring. Arrow keys navigate lists, menus, and grids; focused sliders step ±5% (arrows), ±20% (PageUp/PageDown), and ends (Home/End) (WCAG 2.5.7). Global `Super` shortcuts belong to the compositor only.
- **Layout-aware shortcuts:** Letter/digit shortcuts match `KeyEvent::shortcut` (base-level char of active XKB layout, so `Ctrl+Z` follows Z on QWERTZ/AZERTY; non-Latin layouts fall back to first configured Latin layout then US position; AZERTY digit-row symbols resolve to digits). `Ctrl`/`Alt` `mapped` follows the same rule for terminals. Function and navigation keys match by position.
- **Composed input (`zwp_text_input_v3`):** Focused `TextArea`/`TextField` reports caret, surrounding text, and kind (multiline; passwords never share text). Committed text enters via `on_key` (deletions as Backspace/Delete); preedit draws underlined at the caret. Custom app entries use `App::text_entry` and `App::on_preedit`. State sends only on change.
- **IME host (`zwp_input_method_v2`, `zwp_virtual_keyboard_v1`, `SurfaceRoleSpec::InputPopup`):** On an inherited connection offering `zwp_input_method_manager_v2` (`crystal-ime`), `WaylandRuntime` binds the IM and virtual keyboard, routes `InputMethodEvent` to `App::on_input_method`, and creates `zwp_input_popup_surface_v2` surfaces (candidates/emoji picker and the bottom-docked on-screen keyboard via `App::view_surface`) via `SurfaceRoleSpec::InputPopup` sharing SHM pools, damage, theme, glass, and pointer handling.
### Semantics (`crystal_ui::a11y`, contract in `accessibility.md`)

- Default roles/labels come from widgets (`Button`, `IconButton`, `Chip`→`Toggle`, `Label`, `Slider` `NN%`, `SearchField`, `TextField`/`TextArea`; clickable panel/label/image/custom → `Button` from descendant text; layout containers & unstyled panels flatten; dividers, scrollbars, indicators, unlabelled images omit).
- `Node::semantics(Semantics { role, label, description, sensitivity, live, checked })` is stored as `Option<Box<Semantics>>` (1 pointer when unset); `Node::person_only()` marks a node/subtree `Private` without overwriting other semantics; shared builders annotate menus, tabs, dialogs, scrim (`Dismiss`), switches, and toggle tiles. Custom widgets implement `CustomWidget::describe` and optionally `CustomWidget::text_content` (e.g. Onyx terminal grid). `Tree::path_at` resolves innermost-first drop target paths through `Scroll` clipping.
- `Sensitivity::Secret` (subtree-wide; automatic on password `TextField`, even when shown) exports only role, explicit `Semantics::label`, and flags — never reads widget text into a `String`. `Private` is flagged for compositor enforcement.
- `a11y::snapshot(&tree)` enforces limits, runs codec `sanitize` + `validate`, and uses stable `WidgetId`s (app key or structural hash of parent/index/kind). `a11y::perform` / `a11y::perform_at` (refuses `Stale` on generation mismatch) returns the node's `Msg` or a `Refusal`.
- Runner binds `crystal_a11y_provider_v1`: zero work without a subscriber; snapshots build only on `snapshot_request`; subscribed surfaces send one `changed` per committed frame when `Tree::semantic_revision` advances (rebuilds/focus only, never hover/animation, and only structure changes inside secret subtrees). `Private` roots send `set_private` before first commit. `perform` dispatches through `update` (and `SetValue` on a focused text field replaces its contents via committed input-method text, including masked password fields without reading them back).

## Testing

- Headless widget golden renders per widget, side (bright/dim), and breakpoint.
- Acceptance tree check failing if any text token falls on the wrong side of 0.5 luminance for its surface (`design.md`).
- Idle tests asserting zero wakeups over 10 s for an unchanged window.
- Memory tests checking each app's RSS against budgets in `design.md`.
