# crystal-ui — Application Framework Design

Crystal's apps (Onyx, Lattice, Refract, Beryl, Opal, Quartz) and the shell need a shared
UI framework. There is no GUI toolkit, layout engine, icon library, or
widget crate to borrow: `crystal-ui` is written from scratch in this
workspace, on top of its own `client` module (Wayland client) and
`crystal-renderer` (software canvas). The third-party crate allowlist in
`crates/crystal-acceptance` stays closed; only the Opal app has its own
list, for picture decoders (`opal_design_spec.md`), and `crystal-sys` its
own, for the keyring session's cryptography (`SYS_ONLY_PACKAGES`), which
apps reach only through `crystal_sys::secret_session`.

The framework is built **as the apps need it**: widgets an app requires
go into `crystal-ui`, never inside the app.

Visual rules and widget behavior come from `ui_design_spec.md`. Energy and
memory rules come from `CLAUDE.md` and override everything here.

## Goals

1. **Zero work when idle.** A UI that is not changing does not wake up.
   Redraws come only from input, a data change, or a running animation.
2. **Draw only damage.** Widgets mark themselves dirty. The framework
   repaints only dirty rectangles and commits only that damage. Damage
   rectangles merge as in the compositor (`crystal_renderer::DamageList`):
   only when they overlap or continue each other along a whole edge, so a
   merge never adds a pixel nobody damaged. An app keeps at most 16 and
   collapses to their bounding rectangle beyond that.
3. **Bounded memory.** One retained widget tree per window, no per-frame
   allocation, bounded glyph and icon caches.
4. **One look everywhere.** The adaptive look (tokens derived from the
   wallpaper) applies to every app automatically.
5. **Desktop and phone from one tree.** Widgets adapt at the 640px compact
   breakpoint (sidebar to drawer, sidebar list to pushed pages, right-click
   menus to action sheets).

## Crate layout

```
crates/crystal-ui/
  src/lib.rs         App trait, surfaces, run entry points
  src/event_loop.rs  the run loop: one Runner per app, one method a phase
  src/config.rs      the session configuration the runner follows
  src/client.rs      Wayland client: one connection, many surfaces
  src/geom.rs        Rect, Size, Insets, logical/physical scale
  src/tree.rs        retained widget tree, stable ids, dirty flags
  src/layout.rs      row/column/grid/stack, measure + arrange
  src/event.rs       pointer, keyboard, focus, long-press, double-click
  src/text.rs        text layout: wrapping, ellipsis, selection
  src/icon.rs        Font Awesome SVG subset → cached alpha masks
  src/anim.rs        short, deadline-driven animations
  src/theme.rs       crystal_theme_v1 → adaptive tokens (the derivation
                     itself lives in crystal-renderer, shared with the
                     compositor's window frames)
  src/thumbs.rs      shared freedesktop thumbnail cache: MD5 URI lookup,
                     sandboxed thumbnailers, hard entry and RGBA byte bounds
  src/a11y.rs        semantics and accessibility export
  src/widgets/       one file per widget family
  src/dnd.rs         drag-and-drop (text/uri-list), file:// URIs,
                     percent escapes, shell quoting
  src/format.rs      byte sizes, file names, natural name order
  src/gpu.rs         GPU-drawn surfaces for apps that need them
  src/task.rs        background jobs on short-lived threads
  src/apps.rs        installed apps (desktop entries)
  src/appicon.rs     app logos from icon themes
  src/autostart.rs   XDG autostart
  src/runner.rs      how program files start
  src/userdirs.rs    XDG user directories
  src/wallpaper.rs   the built-in wallpapers
  src/sound.rs       event sounds
  src/dbus.rs, dbus/ D-Bus: one connection and wire format (dbus/bus.rs),
                     the notification service on it, and clients
                     (BlueZ, NetworkManager, power modes, logind and
                     other system services)
  src/pulse.rs       PulseAudio native-protocol client
  src/pipewire.rs    PipeWire native-protocol client
  src/ipp.rs         IPP client for CUPS
```

`crystal-renderer` gains only drawing primitives (anti-aliased paths,
icon masks, text runs). Anything that knows about widgets lives in
`crystal-ui`. No crate other than `crystal-sys` touches the OS.

## Run loop

```
loop {
    wait on: Wayland socket, app descriptors, theme updates, next deadline
    dispatch events → widgets update state → mark dirty
    if dirty and the previous frame callback has fired:
        layout dirty subtrees → paint damage → commit damage
}
```

- The loop blocks in `crystal_sys::poll::wait` on real descriptors only.
  Apps register their own descriptors (a PTY, inotify, netlink) through
  `App::sources()`.
- The only timer is the earliest deadline among running animations,
  banner/long-press timers the app owns, the focused field's caret blink,
  and app deadlines. With no deadline, the loop sleeps with no timeout.
- Rendering waits for the compositor's frame callback, so a hidden or
  unchanged window draws nothing.
- `run_with_options` (and `run_without_surface` for daemons such as
  `crystal-ime` that open surfaces only on demand) returns large freed
  allocations to the system
  (`crystal_sys::process::return_large_allocations`), so an app's `main`
  does not.

```rust
pub trait App {
    type Msg;
    fn view(&self, cx: &mut ViewCx<Self::Msg>) -> Node;  // build or diff the tree
    fn update(&mut self, msg: Self::Msg, cx: &mut UpdateCx) -> Redraw;
    fn sources(&self) -> SourceSet<'_>;                   // extra fds to poll
    fn on_config(&mut self, config: &Settings, cx: &mut UpdateCx) -> Redraw;
    fn on_config_error(&mut self, error: &ConfigError, cx: &mut UpdateCx) -> Redraw;
    fn accepts_files(&self) -> bool;                      // false
    fn on_files(&mut self, paths: Vec<PathBuf>, cx: &mut UpdateCx) -> Redraw;
    // … and the other hooks, each with a default
}
```

`view` runs only when the app reports a change. Its result is diffed
against the retained tree by widget id, so only nodes that really changed
are marked dirty.

### What the runner does for every app

- **Configuration.** An app passes a `config::Settings` in
  `RunOptions::config` (`Settings::open()` for the session file). The
  runner watches the file in its own poll set, reloads it, and applies
  the shared preferences to every surface, including ones opened later:
  text size, bold text, reduced transparency, the double-click time, and
  the motion policy. Then it calls `App::on_config` once right after
  `init` and again after every change. A change is a reload that differs,
  a damaged file that parses again, or a `Settings::save` (or `reload`)
  through any clone of the handle, which the runner sees after the
  current callback without waiting for the file watch. A file that no
  longer parses calls `App::on_config_error` and keeps the last valid
  configuration; `Settings::file_is_valid` says whether the file parsed
  when last read or written. Apps keep a clone of the
  `Settings` to read or save it later; clones share one store and one
  `Arc<Config>`. Without `RunOptions::config` (the greeter, capture,
  tests) the runner reads no file.
- **Motion.** `config::animations_disabled()` is the only reader of
  `CRYSTAL_DISABLE_ANIMATIONS` and `--no-animations`.
  `config::motion_policy` combines it with `animations` and power saver;
  apps that run their own tweens take the policy from
  `Settings::motion_policy`. While motion is off, carets do not blink.
- **Caret blink.** The runner ticks the focused field (the one last
  given `set_focus(true)`) itself. It blinks for 10 s after the last
  input, then stays on; with no focused field, or with motion off, there
  is no blink deadline.
- **Dropped files.** An app whose `accepts_files` is true gets
  `text/uri-list` drags accepted for it, an accent outline around its
  primary surface while one hovers, and the dropped paths in
  `on_files`. The outline is a border on a panel that always wraps the
  primary view, so a hover repaints only the border. The `on_drag_*`
  and `on_drop` hooks stay for apps with their own drag and drop
  (Lattice).

## GPU content

Widgets draw on the CPU into SHM. A widget frame touches a few thousand
pixels, which costs less energy than waking the GPU, and SHM needs no
driver memory in the app. This is the default for every surface.

An app whose content is GPU work (video, 3D, games) uses
`crystal_ui::gpu::GpuSurface` instead:

- It opens Vulkan (`crystal_sys::gpu::Device`) on the compositor's render
  node, which `WaylandRuntime::gpu_target` reports from
  `zwp_linux_dmabuf_v1` feedback.
- It renders into two images it shares as dma-bufs. Drawing uses a
  `crystal_sys::gpu::Frame`; `present` submits the frame, attaches the
  frame's fence to the buffer, and commits.
- The compositor samples the buffer in place and waits for the fence on
  its GPU, so the app never blocks on its own rendering.
- `RuntimeEvent::BufferReleased` returns a buffer. With both buffers held,
  the app draws nothing, which paces it to the display.
- When the compositor renders in software (no `gpu_target`),
  `GpuSurface::new` fails and the app draws into SHM.

Apps reach the GPU only through `crystal-sys`, like any other OS API, so
there is no raw Vulkan or GL handle. Programs that bring their own GL or
Vulkan (Firefox, mpv, games) use the standard protocols through their
toolkit's EGL or Vulkan WSI. `crates/crystal-ui/examples/gpu_demo.rs` is
the smallest example.

## Adaptive theme

The compositor already measures the glass cache. It publishes the result
to every Crystal client over the private protocol:

```
crystal_theme_v1.tokens(side, k, wallpaper_luma, accent, flags)
```

`theme.rs` derives the full token set from those numbers using the tables
in "Adaptive look" (`ui_design_spec.md`): side text colors, glass tints
with `k`, the card and reading-layer shades from the backdrop brightness
`B`, and the solid fallbacks when blur is off. Widgets read tokens only
through the theme, never as literals. A theme event marks the whole tree
dirty once. Theme changes are rare: wallpaper, accent, or glass toggles.

Window glass: a window declares its translucent regions (frame, title bar,
sidebar, page) with `crystal_glass_v1.set_regions`. The compositor blurs
behind those regions using the ¼-scale cache, and only where damage
touches them. Apps draw their tint over transparent pixels and never blur
anything themselves.

## Layout

- Units are logical pixels. The window's scale factor converts them at
  paint time, with whole and quarter steps only.
- Containers: `Row`, `Column` (gap, padding, align, justify, grow), `Grid`
  (fixed columns or auto-fill with a minimum width), `Stack` (overlay),
  `Scroll` (one axis). That covers every screen in the demo.
- `Node::row(children)` and `Node::column(children)` build a row or column
  with default props. One that sets gap, padding, align, or justify is
  built as `Row::new(children).with_gap(8.0)….node()` (likewise `Column`).
- Two passes: `measure(constraints) -> Size`, then `arrange(rect)`. Results
  are cached per node and cleared only on dirty nodes and their ancestors.
- `Breakpoint::Compact` is true below 640 logical px. Widgets can render a
  compact variant (see Navigation).

## Text

- Fonts: Geist and Geist Mono, loaded with the allowlisted `ttf-parser`.
  Other scripts and emoji come from a fallback chain: known files by their
  usual path, or by file name anywhere under the font folders (one bounded
  scan when a path misses), then up to 64 other Noto Sans script faces the
  scan found, scripts in everyday use first. Fallbacks open only when a
  character misses every earlier face. A CJK collection (`.ttc`) uses the
  face for the locale's region (`SC`, `TC`, `HK`, `KR`, `JP`). Fonts
  outside the system trees are read, not mapped (a file rewritten in place
  would fault a mapping), so a user-installed font costs its size in each
  process.
  Glyphs are rasterized by `crystal-renderer` into a bounded atlas
  (`glyph cache` budget: 2 MB).
- Layout: shaped, BiDi-ordered runs with kerning, word wrap, line clamp,
  and ellipsis. Wrapping keeps repeated spaces and tabs inside a line and
  drops the whitespace where a line breaks. Ellipsis and long-word breaks
  cut at grapheme boundaries, found by binary search. Tabular digits come
  from the font's `tnum` alternates where present. Views that size a node
  before layout (menus, tooltips) measure with `text::view_text_width`.
- Editing (`TextField`, `TextArea`): carets and selections sit on the
  shaped line's caret stops (`FontMeasure::caret_stops`, one per
  grapheme), so they follow RTL and complex scripts; the line-number
  gutter counts lines from a cached anchor, not from the document start.
  Caret, selection, clipboard through
  `crystal-ui::client`, word and line motion, undo for the last 100 edits.
  A password field (`TextField::password`) keeps no undo history, takes
  no composed text even while shown, and zeroes every buffer it frees;
  `take_secret` moves its text into a `SecretString` without a copy.
  `node_with(fn(EditorPointer) -> Msg)` builds an editor's node with one
  message for presses and drags (and, multi-line only, the wheel).
  `FieldBox` draws a single-line field's box: the `Window2` fill, an
  `Edge` border that turns `Accent` while focused, an optional leading
  icon, and a placeholder while the field is empty (`prompt_field` uses
  it).

## Icons

- Source: Font Awesome Free 6 Solid (CC BY 4.0), shipped as the SVG path
  data of the roughly 40 glyphs Crystal uses, in
  `crates/crystal-ui/icons/`.
- `icon.rs` parses the SVG path subset FA uses (M, L, H, V, C, S, Q, T, A,
  Z, relative and absolute), flattens curves, and fills with non-zero
  winding into an anti-aliased alpha mask, using `crystal-renderer`'s path
  filler.
- Masks are cached per (glyph, pixel size), with an LRU bound of 1 MB.
  Drawing an icon blends the mask with a token color.
- Window controls (minimize, maximize, close) are 1.4px line glyphs drawn
  directly, not FA icons.

## Thumbnails

- `crystal_ui::thumbs` implements the freedesktop.org Thumbnail Managing
  Standard so Lattice, [`FileChooser`], `xdg-desktop-portal-crystal`,
  Opal, Beryl, and Refract share one on-disk cache under
  `$XDG_CACHE_HOME/thumbnails/` (`normal/`, `large/`, and `fail/crystal/`),
  keyed by the in-house RFC 1321 MD5 of each file's `file://` URI and
  validated against `Thumb::MTime`. Directories are mode `0700` and
  written files are mode `0600`.
- Missing thumbnails are generated on one short-lived worker thread,
  ordered from the files on screen outward: PNG, JPEG, and BMP are scaled
  in-house; other formats run installed `/usr/share/thumbnailers` inside
  `bubblewrap` (no network, no home, read-only `/usr`, single input file,
  private `/tmp`) or, when `bubblewrap` is unavailable, resource limits
  only on trusted files under home. Every child process is killed after
  10 s or on cancellation and always reaped. When the queue empties, the
  worker exits so an idle window makes zero wakeups.
- Resident decoded RGBA buffers are strictly bounded by both entry count
  and total byte budget (`ThumbBudget`): 128 entries / 4 MiB by default
  (Lattice), and 32 entries / 1 MiB in `FileChooser` (serving the portal,
  Opal, Beryl, and Refract). Out-of-window entries seen longest ago are
  evicted first; leaving a folder frees every decoded buffer and cancels
  any active worker.

## Widgets

Built in the order the apps need them:

| Family | Widgets | First needed by |
|---|---|---|
| Basics | Label, Icon, Button, IconButton, Chip, Divider | Onyx |
| Containers | Group (bubble), Row with label/value/control, Footnote, Card, Hero | Refract |
| Inputs | Switch, Slider, Select (popup list), Segmented, RadioCards, TextField, TextArea, Swatches | Refract, Beryl |
| Data | Grid view, List view, SubGroup header (Windows 11 style, collapsible), Gauge, UsageBar, SegmentedBar, SignalBars | Lattice, Refract |
| Navigation | Sidebar, Toolbar (back/forward, title), Breadcrumb, Tabs (pills and attached) and the TabSet model, Drawer, PushStack (iOS list → detail) | Lattice, Refract |
| Find | FindBar (query, `n / m` count, previous/next/close, optional replace row) | Beryl, Onyx |
| Overlays | ContextMenu (strip + rows + flyouts), ActionSheet, Popover, Dialog (Properties), Tooltip, Toast/OSD | Lattice |
| Choosers | FileChooser (Places, breadcrumb, filtered list with cached thumbnails, image and cached-thumbnail preview; folders, previews, and thumbnails read on worker threads, the host polls `FileChooser::source`), Thumbnail | Refract |
| Feedback | Focus ring, scroll bars that auto-hide, pressed and hover states | all |

### Menus

One model drives every context menu:

```rust
pub struct MenuSpec { title, subtitle, icon, strip: Vec<Action>, items: Vec<Item> }
pub enum Item { Action(Action), Sub(Label, Vec<Item>), Separator }
pub struct Action { label, icon, shortcut, checked, disabled, danger, in_strip, msg }
```

- Desktop: `ContextMenu` with the icon strip, rows, and flyout submenus.
  Actions in the strip are never repeated as rows.
- Compact: `ActionSheet` from the bottom, with a header, strip buttons,
  grouped rows, and a separate Cancel. Submenus push with a back row.
- Long-press (480ms, 8px slop) opens the compact form. The tap that follows
  is swallowed.
- `MenuState` holds the open menu; the app keeps it as an overlay layer
  over its view, sends `MenuEvent`s back to it, and acts on the
  `MenuResult`. The menu is laid out inside the window: it moves to stay
  in view and scrolls when the window is shorter than it.
- Floating glass inside a window (menus, sheets, tooltips) clears the
  window's own pixels under its card before tinting, so the card frosts the
  compositor's backdrop instead of showing the content beneath it unblurred.
  With blur off it is the solid `glass strong` and clears nothing.

### Tabs and find

- `TabSet<T>` holds an app's open tabs: at least one, at most a limit,
  the active one, and the hovered one. It derefs to a slice, so only
  `open` and `close` change the count; both keep the active index on the
  right tab and drop the hover. Closing the last tab is the app's choice
  (Onyx quits, Beryl opens a fresh scratch tab, Lattice keeps it).
  `switch_key` maps Ctrl+Tab and Ctrl+PageDown to the next tab and
  Ctrl+Shift+Tab and Ctrl+PageUp to the previous one. Apps draw the strip
  with `Tabs`.
- `FindBar<M>` holds a find bar's query and replace `TextField`s, whether
  the replace row and match case are on, and the app's matches of any
  type `M` with the active one. The app finds the matches; the bar steps
  through them with wrap-around, shows `n / m`, and maps Escape (close),
  Enter and Shift+Enter (next, previous), Enter in the replace field, and
  Tab between the fields (`FindBar::key`). `FindBar::view` adds the
  match-case chip and replace row when asked; `inline` draws it on the
  window's own glass (Onyx) instead of a panel layer.

### Navigation patterns

| Desktop | Compact |
|---|---|
| Sidebar + content (Lattice, Refract) | Drawer (Lattice) or PushStack list → detail (Refract) |
| Toolbar back/forward history | iOS back button to the list |
| Right-click menu | Long-press action sheet |
| Double-click to open | Single tap to open |

## Configuration

`crystal-config` owns the shared schema-version-1 file
`$XDG_CONFIG_HOME/crystal/config.json`: theme, accent, wallpaper, blur,
animations, keyboard layout, Quick Settings state, `banner_seconds`,
`muted_apps`, `taskbar_pins` (app ids or absolute program paths), and
`runners`.

- Writes go to a same-directory temporary file, then fsync, atomic rename,
  and a parent-directory fsync.
- Readers watch the file with inotify and apply changes live (apps
  through the runner, see "What the runner does for every app"). A
  malformed edit keeps the last valid configuration and shows a
  configuration-error notification.
- `crystal-refract` flags edit the same store for scripts and tests, for
  example `--accent '#00d4ff' --blur 12`, `--banner-seconds 8`,
  `--notifications crystal.onyx off`, or `--night-light on`.
- `runners` run program files (`crystal_ui::runner`, used by Lattice and
  the taskbar). `%f` is the file's path, appended when absent:

  ```json
  "runners": [
    { "name": "Wine", "extensions": ["exe", "msi"], "command": ["wine", "%f"] }
  ]
  ```

## Animation

- Only the motions in the spec's motion table, all with one ease-out curve.
  Each animation is a deadline the loop wakes for. When the last one ends,
  the loop sleeps again.
- `reduce_motion`, power saver, the `animations` config,
  `CRYSTAL_DISABLE_ANIMATIONS`, and `--no-animations` set every duration
  to zero. The runner applies the policy to every surface itself.

## Accessibility and input

- Every interactive widget is focusable, with a 2px accent focus ring.
  Arrow keys move within lists, menus, and grids. A focused slider steps
  5% with the arrows, 20% with Page Up and Page Down, and goes to its ends
  with Home and End, so no slider needs dragging (WCAG 2.5.7).
- Keyboard shortcuts are declared per window and shown in menus. Global
  shortcuts (Super) belong to the compositor, never to apps.
- Letter and digit shortcuts match `KeyEvent::shortcut`, the base-level
  character of the active XKB layout, not the key's US position: Ctrl+Z is
  the key marked Z on QWERTZ and AZERTY alike. A key whose active layout is
  not Latin (Cyrillic, Greek) uses the first configured Latin layout, then
  the US position, as GTK and Qt do; a digit-row key whose base level is a
  symbol (AZERTY) gives its digit. With Ctrl or Alt held, `mapped` follows
  the same rule, so terminals send the layout's control characters.
  Function and navigation keys still match by position.
- Text size and bold text from Refract › Accessibility scale the type
  tokens, up to 200% (WCAG 1.4.4). Fixed-size controls built around text
  grow with it by `text::control_scale()` (1 to 2): sidebar rows and
  their icons (`category`, Lattice's places), sidebar search fields, and
  the notification centre's ✕ buttons. Sidebars widen by
  `settings::sidebar_width` (1.6× at double) so their labels fit.
- Increase contrast (`contrast`) makes every surface solid, Onyx's
  included, gives secondary text the body text colour and hints the old
  secondary colour, and strengthens edges to 3:1 (`Tokens::high_contrast`).
  Without it, every text token still meets 4.5:1 on the solid `window` and
  `window 2` colours.
- **Composed input and the emoji picker** (`zwp_text_input_v3`): the
  focused `TextArea` or `TextField` (the one last given `set_focus(true)`
  or typed into) is enabled with its caret, its text around the caret, and
  its kind (multiline; password fields, shown or not, share no text).
  The input method's committed text reaches the app as typed characters
  through `on_key` (deletions as Backspace and Delete), so the app's own
  change handling runs; composed text is drawn underlined at the caret.
  An entry the app keeps itself reports itself with `App::text_entry`
  (and may show composed text from `App::on_preedit`). State is sent only
  when it changed.
- **Input method host** (`zwp_input_method_v2`, `zwp_virtual_keyboard_v1`,
  `SurfaceRoleSpec::InputPopup`): when the compositor offers
  `zwp_input_method_manager_v2` on an inherited connection (`crystal-ime`),
  `WaylandRuntime` binds the input method and virtual keyboard, delivers
  their events through `App::on_input_method` (`InputMethodEvent`), and
  creates `zwp_input_popup_surface_v2` surfaces via
  `SurfaceRoleSpec::InputPopup` sharing the same SHM buffer pool, damage
  tracking, theme, glass, and pointer handling.

### Semantics and accessibility

The contract is `accessibility_agent_spec.md`. `crystal_ui::a11y` holds the
app side.

- Every widget reports a default role and label from what it already holds.
  `Button`, `IconButton` (its accessible label), `Chip` (a `Toggle`, checked
  when selected), `Label`, `Slider` (value `NN%`), `SearchField`, and the
  `TextField`/`TextArea` editors all do. A clickable panel, label, image, or
  custom widget becomes a `Button` whose label is its descendants' text.
  Layout containers (`Row`, `Column`, `Grid`, `Stack`, `Scroll`, and panels
  without glass or a background) are flattened. Dividers, scrollbars,
  indicators, and unlabelled images are left out.
- `Node::semantics(Semantics { role, label, description, sensitivity, live,
  checked })` overrides the defaults. It is stored as
  `Option<Box<Semantics>>`, so a node without overrides costs one pointer.
  The shared builders set it on menus (`Menu`, `MenuItem`), tabs (`TabList`,
  `Tab`), dialogs and prompts (`Dialog`), the scrim (`Dismiss`), switches,
  and toggle tiles (`Toggle`).
- `Sensitivity::Secret` applies to the whole subtree, and a password
  `TextField` is secret automatically, also while shown. A secret node exports its role, its
  explicit `Semantics::label`, and its flags. Its widget text is never read
  into a `String`. `Private` is flagged for the compositor to enforce.
- `CustomWidget::describe` (default `None`) gives a custom widget a label.
- `a11y::snapshot(&tree)` builds the snapshot from the last layout. It
  enforces the limits as it goes and then runs the codec's `sanitize` and
  `validate`. Node ids are the retained `WidgetId`: the app's key, or the
  structural hash of parent, index, and kind, which stays stable across
  rebuilds. `a11y::perform(&tree, id, action, value)` returns the node's own
  `Msg`, or a `Refusal`. The runner calls `a11y::perform_at`, which first
  refuses (`Stale`) unless the tree is still at the snapshot generation the
  compositor passes along.
- The runner binds `crystal_a11y_provider_v1` when it is offered. Without a
  subscription a surface does no extra work: no snapshot, no message, no
  timer. A snapshot is built only for a `snapshot_request`. While a surface
  is subscribed, a committed frame whose `Tree::semantic_revision` moved
  sends one `changed`. The revision moves on rebuilds and focus changes, not
  on hover or animation, and inside secret content (a `Secret` subtree or
  a masked editor) only on structure changes, so typing a password reports
  nothing. A surface whose root is `Private` sends `set_private` before its
  first commit. `perform` delivers the message through the same
  `update` path as a click. Focus moves keyboard focus. Nothing synthesises
  input.

## Testing

- `crystal-ui` widgets render headless to buffers, and golden images are
  compared per widget, per side (bright and dim), and per breakpoint.
- An acceptance check walks the tree and fails if any text's color falls on
  the wrong side of 0.5 luminance for its surface (spec "Adaptive look",
  step 5).
- Idle tests assert zero wakeups for an unchanged window over 10 seconds.
- Memory tests report each app's resident size against the budgets in
  `ui_design_spec.md`.
