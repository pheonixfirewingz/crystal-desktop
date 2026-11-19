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
| `crystal-renderer` | `Canvas` (fill, blend, gradient, `rounded_fill`, `rounded_border`, `shadow`, blits, damage clip), `BlurCache`; `glass.rs` (¼-scale box blur, saturation, `glass_rim`, `GLASS_ALPHA`); `shape.rs` (SDF `circle`/`line`/`arc`/`polygon` and an `icon` module: status icons, window controls, Start logo, cursor); `font.rs` (`SoftwareFont`, 16-sample supersampled glyphs, kerning, **unbounded** glyph `HashMap`, no Geist lookup); `Theme` with `DARK`/`LIGHT` palettes and old geometry constants (36px title bar, 46px controls, 10px window radius, 32px top bar, 60px dock) | 1, 2, 4, 5 |
| `crystal-comp` | `desktop.rs` (`DesktopState`, layers, decorations, `set_light_theme`, `Backend`, headless backend), `inner.rs` (the inner Wayland server, ~5,600 lines: windows, focus, floating drag/resize, 3 workspaces, keys, the hand-written `crystal_shell_v1`, and the Start search state), `nested.rs`, `drm/` | 2, 4, 5, 7 |
| `crystal-ui` | `client.rs` (Wayland client window: events, popups, clipboard, frame callbacks, and a bitmap-font `Canvas` with literal colors that the apps draw with), `dbus.rs` (`org.freedesktop.Notifications` service thread with a `Waker`). No App trait, tree, layout, or widgets yet | 3 onward |
| `crystal-shell` | top bar (`bar.rs`), dock (`dock.rs`), Start (`start.rs`), Quick Settings and the desktop menu (`popover.rs`), top-right notification cards (`notify.rs`, max 4), status sources (`status.rs`: sysfs battery/backlight/net, wpa_supplicant socket), `pulse.rs` (PulseAudio native-protocol client), `ui.rs` (`Painter` drawing helpers), procedural aurora wallpaper (`wallpaper.rs`), app discovery (`apps.rs`) | 2, 5, 6, 7, 9 |
| `crystal-config` | schema v1: `theme` (Dark/Light), `accent`, `wallpaper` (path), `blur` (default 10), `animations`, `keyboard_layout` | 2, 5, 11 |
| `crystal-sys` | fd, fs, unix sockets, shm, poll + `Waker`, pipe, process, signal, drm, input, vt, pty, `watch::DirectoryWatcher` (inotify), time. No netlink, uevent, or backlight API yet | 5, 10, 11 |
| `crystal-onyx`, `crystal-lattice`, `crystal-refract` | working apps drawn with `crystal_ui::client::Canvas` (bitmap text, literal colors). Lattice has tabs and freedesktop Trash; Refract also has an atomic command-line config editor; Onyx has find | 8, 10, 11 |
| `crystal-protocol-gen` | a small parser for Wayland protocol XML (interfaces, opcodes, fd counts). Nothing generates code from it today; the private protocol is hand-written in `inner.rs` | 2 |
| `crystal-acceptance` | nested-frame goldens at 800×450 and 1280×720, `--audit-lock`, portability checks | 13 |

---

## Shared preamble (paste first, every time)

```text
You are working in os/userspace/crystal-desktop, a separate GPL-3.0-or-later
Rust workspace inside LunaOS. Run every command from that directory. The
LunaOS root rules (cargo xtask, no crates.io) do not apply here.

Read first, and follow exactly:
- CLAUDE.md: energy first, memory second, everything else third. Block in
  crystal_sys::poll::wait on real descriptors, timers only for real
  deadlines, draw only damage, render only after the previous frame,
  reap child processes, bound every cache and queue, no per-frame
  full-screen allocations.
- plan/build_prompts.md, "Starting point": what already exists. Extend or
  replace it; do not write a second copy beside it. Delete code your step
  makes dead.
- plan/ui_design_spec.md: the visual and behavioral source of truth
  (adaptive look, glass, icons, taskbar, window management, shortcuts,
  notifications, phone layout, context menus, motion, efficiency budget).
- plan/crystal_ui_framework.md: the design of the from-scratch UI framework.
- The app spec for this step, if any: plan/lattice_design_spec.md,
  plan/settings_design_spec.md, plan/tray_widgets_design_spec.md,
  plan/onyx_design_spec.md.
- web-demo/: the interactive reference. Open web-demo/index.html in a
  browser and match its look and behavior. URL options select states:
  res (e.g. phone), wall (aurora, midnight, dusk, ember, snow, nebula),
  layout (tiling, floating), ws (1-9), app, page (a Refract page),
  open (start, quick settings panel, centre, switcher, home), screens,
  drawer. Example: ?res=phone&page=wifi or ?wall=midnight&ws=2.

Hard rules:
- Do not add third-party crates. The allowlist in crates/crystal-acceptance
  is closed (png, ttf-parser, serde_json, and their required deps). Write
  everything else yourself: no GUI, layout, SVG, icon, async, or Wayland
  crates.
- All OS access goes through crates/crystal-sys. Other crates may not use
  std::os, extern, or inline asm. When you add an API: declare it in
  src/lib.rs, implement it in src/linux/, stub it in src/luna/ with
  luna_gap!, add it to the parity test, and document it in PORTING.md.
- The compositor core never branches on the backend. Backend code goes
  behind crystal_comp::desktop::Backend.
- Widgets belong in crates/crystal-ui, never inside an app or the shell.
- Colors come from the adaptive theme tokens only. There is no light or
  dark mode. No literal colors in widgets, the shell, or apps (the
  per-app glyph colors in the spec's icon table are data, not styling).
- Global shortcuts (Super) belong to the compositor, never to apps.
- Keep the web demo and the specs in step: if you must deviate, update the
  spec and say why.

Before you finish, run and pass:
  cargo fmt --all -- --check
  cargo test --workspace --all-targets
  cargo clippy --workspace --all-targets -- -D warnings
  cargo run -p crystal-acceptance -- --audit-lock
Check idle in a nested session (CLAUDE.md, "Idle check"). Build output goes
to the LunaOS top-level target/; do not hard-code target/debug.
Then report what changed, what you verified, and anything left undone.
```

---

## 1. Renderer: path filler, glass tint, text runs

```text
Goal: give crystal-renderer the drawing primitives the new design needs.
No widget logic in this crate. Today it has SDF shapes (shape.rs), a
supersampled glyph rasterizer with its own outline builder (font.rs), and
glass.rs with blur, saturation, and glass_rim.

Build:
1. A public anti-aliased path filler (new path.rs): move/line/close plus
   quadratic and cubic Béziers flattened to a 0.2 px tolerance, non-zero
   winding, exact coverage accumulated per scanline (signed-area method).
   Fill into a reusable 8-bit alpha mask or straight into the clipped
   Canvas with a color. Move font.rs's outline builder onto it, so glyphs
   use the same filler instead of 16-sample supersampling.
2. Rounded rectangles with per-corner radii through the path filler.
   Re-implement rounded_fill and rounded_border on it, and add a 1px inner
   stroke helper (top-only, bottom-only, full ring) for rim, edge, and
   shade lines. Keep the SDF shapes for the window controls, logo, and
   cursor.
3. The glass tint from the spec's "Glass material": vertical gradient from
   glass hi to glass at 46% of the height, then a 1px rim on the top
   inside edge, a 1px edge outline, a 1px shade on the bottom inside edge,
   and the floating shadow (offset 0/12, blur 32, spread -8). Take the
   colors as parameters (step 2 supplies tokens). It draws over pixels the
   compositor has already blurred; it never blurs. Replace glass_rim and
   GLASS_ALPHA with it. Set the backdrop defaults to the spec: blur radius
   28, saturation 1.7.
4. Text runs: split layout from drawing. layout(text, face, size) returns
   glyph ids, positions, and advances with kerning; draw_run blends a run
   with gamma-correct coverage. Measure returns the same advances.
5. Bound the glyph cache: an LRU keyed by (face, glyph, size) with a 2 MB
   byte budget shared by both faces. Expose its byte size for tests.
6. Fonts: look up Geist and Geist Mono first (CRYSTAL_FONT still wins for
   the UI face), then Adwaita Sans, Cantarell, DejaVu Sans; for mono,
   JetBrains Mono, then DejaVu Sans Mono. Do not bundle font files.
7. Mask blitting: blend an 8-bit mask at (x, y) with a premultiplied
   color, clipped to the damage clip. Icons (step 3) and glyphs use it.

Tests: golden images for paths (circle, per-corner rounded rect, a
Font Awesome glyph path) at 1x, 1.25x, and 2x; glyph goldens that still
match the old ones within a small tolerance; a test that a 100×100 fill
allocates nothing after warm-up; a test that the glyph cache never exceeds
2 MB.

Acceptance: no per-frame heap allocation in the fill paths, damage
clipping respected, all goldens pass, existing callers still compile.
```

## 2. Adaptive look: measure, derive, broadcast

```text
Goal: implement "Adaptive look" from plan/ui_design_spec.md end to end and
remove light and dark mode. Today crystal_config::Theme is Dark/Light,
crystal_renderer::Theme has DARK/LIGHT palettes, DesktopState has
set_light_theme, and the shell's wallpaper.rs draws one aurora with a dark
flag.

Build:
1. Tokens: replace crystal_renderer::Theme's palettes with a pure function
   (new theme.rs) from (L, previous side, accent, glass on/off) to Tokens.
   Implement exactly: side with hysteresis (0.45/0.55), k per side, the
   glass / window glass / window page tint tables, backdrop brightness B,
   the card and reading-layer shades from B, the solid fallbacks, text
   tokens per side, on accent, and custom accent handling with the six
   presets. It lives in crystal-renderer so the compositor's decorations
   and crystal-ui share one implementation. Unit-test it against every
   number in the spec's tables.
2. Measure: in crystal-comp, keep a ¼-scale blurred copy of the wallpaper
   layer (the glass cache). Rebuild it only when the wallpaper buffer, the
   output size, or the scale changes, never per frame. Compute the mean
   luminance L overall and under each shell surface's region.
3. crystal_theme_v1, a private protocol: event tokens(side, k, L, accent,
   flags). Send it to each Crystal client on bind and on change only.
   Write it the same way as crystal_shell_v1 (opcodes in inner.rs, client
   side in crystal-ui's client.rs). Describe both protocols in
   protocols/crystal_shell_v1.xml and protocols/crystal_theme_v1.xml and
   add a test that parses them with crystal-protocol-gen and checks the
   opcode tables on both sides match.
4. crystal_glass_v1, a private protocol (same approach, same test):
   set_regions(list of rect + radius + kind: frame, sidebar, page, panel,
   read, onyx). The compositor blurs behind those regions from the glass
   cache, or live at ¼ scale where a window lies underneath, only where
   damage touches them. Shell surfaces keep using their alpha as the mask.
5. Config: drop `theme` (accept and ignore it in old files, no schema
   bump needed if parsing stays compatible; otherwise migrate). `wallpaper`
   accepts aurora, midnight, dusk, ember, snow, nebula, or a PNG path,
   default aurora. Blur default becomes 28. Remove set_light_theme and
   every Theme::new(dark, ...) caller.
6. Wallpapers in crystal-shell/wallpaper.rs: the six from the spec. The
   five gradients render once per output size; Nebula decodes
   wallpaper.png from Crystal's data directory and falls back to Midnight
   if it is missing. User PNGs are measured like any other wallpaper.

Acceptance: switching the wallpaper between Snow and Midnight flips every
Crystal surface between clear and smoked glass. Unit tests reproduce the
spec values. An idle session still has zero extra wakeups, and changing
nothing sends no theme events.
```

## 3. crystal-ui core

```text
Goal: grow crates/crystal-ui (today: client.rs and dbus.rs) into the
framework in plan/crystal_ui_framework.md: run loop, retained tree,
layout, events, text, theme, icons. Only basic widgets in this step. Keep
client::Canvas working until the apps move off it (steps 8, 10, 11), then
delete it.

Build:
1. The App trait and the run loop (lib.rs): block on the Wayland socket,
   App::sources(), theme events, and the earliest deadline. Render only
   when dirty and after the frame callback. Commit only damage. One loop
   can drive several surfaces (the shell has a taskbar plus panels), each
   with its own tree.
2. A retained tree with stable ids (tree.rs), a diff of view() output
   against the tree, and dirty propagation to ancestors for layout and to
   the damage list for paint.
3. Layout (layout.rs, geom.rs): Row, Column, Grid (fixed or auto-fill min
   width), Stack, Scroll (one axis, auto-hiding thin scrollbar), with
   padding, gap, align, justify, grow. Measure and arrange caches. Logical
   pixels with whole and quarter scale steps.
4. Events (event.rs): pointer enter/leave/press/release/scroll, keyboard
   with focus and a 2px accent focus ring, long-press (480 ms, 8 px slop),
   a double-click threshold, and Breakpoint::Compact (< 640 logical px).
5. Text (text.rs): runs from step 1, wrap, line clamp, ellipsis, tabular
   digits from tnum where present.
6. Theme (theme.rs): consume crystal_theme_v1 into the step-2 Tokens and
   expose them to widgets. A theme event marks the whole tree dirty once.
   Declare glass regions through crystal_glass_v1 from the widget kinds.
7. Icons (icon.rs): parse the Font Awesome SVG path subset (M L H V C S Q
   T A Z, relative and absolute) from crates/crystal-ui/icons/*.svg (Font
   Awesome Free 6 Solid plus the Brands Bluetooth glyph, CC BY 4.0; add
   the attribution file), rasterize with the step-1 path filler into a
   cached mask (1 MB LRU per process).
8. Basic widgets (widgets/): Label, Icon, Button, IconButton, Chip,
   Divider.
9. Animation (anim.rs): deadline-driven, the spec's ease-out curve
   cubic-bezier(0.2, 0.8, 0.2, 1), and zero duration when animations are
   off, motion is reduced, or power saver is on.

Tests: headless goldens for each basic widget on the bright and dim side
and at the compact breakpoint, and an idle test with zero wakeups for an
unchanged window over 10 s.
```

## 4. Window manager

```text
Goal: implement "Window management" and "Keyboard shortcuts" from the spec
in the compositor. Today inner.rs has floating windows only, three
workspaces (clamped with .min(2) in several places), drag and resize,
and these keys: Super tap and Super+R open Start, Super+T opens a
terminal, Super+Q closes, Super+1..3 switch. Window decorations come
from crystal_renderer::DecorationLayout with the old 36/46/10 geometry.

Build:
1. Put the window-management logic in a new pure module
   crystal-comp/src/wm.rs (dwindle layout, snapping, swap, focus by
   direction, workspace lists) with unit tests that need no Wayland. Keep
   inner.rs to protocol and input plumbing.
2. A global layout mode: Tiling (Hyprland dwindle, 10 px outer and inner
   gaps, between the top edge and the 64 px taskbar reserve) and Floating
   (Windows style). Switching keeps every window's rectangle: tiled rects
   become floating geometry, and floating geometry is remembered for the
   next switch. Floating → tiling glides over 200 ms. A 1.1 s "Tiling" /
   "Floating windows" pill confirms the switch.
3. Per-window float in tiling mode (Super+V); floating windows sit above
   tiles.
4. Workspaces 1–9, each a list of windows, switched with a 240 ms
   horizontal slide. Super+1..9, Super+Shift+1..9, Super+scroll. Raise
   the crystal_shell_v1 workspace limits to 0..8.
5. Floating: drag by the title bar, resize from the bottom-right corner or
   Super+right-drag, maximize by double-click (radius 0), edge snapping
   with a translucent accent preview, Super+Shift+arrows to snap
   (left/right halves, up maximize, down restore or minimize).
6. Tiling: Super+drag or title-bar drag over another tile swaps them,
   Super+Shift+arrows swaps, Super+J flips the first split, and
   Super+arrows moves focus in both modes.
7. Window frame: 30 px title bar, transparent over window glass with a
   1px edge line below, 16 px app glyph at x=10, 12.5 px title (text when
   focused, text 2 when not), 40×30 controls drawn as 1.4 px lines, 12 px
   window radius (0 when maximized or fullscreen). Close hover is
   close hover with a white glyph. Tiled windows show only close. The
   focused tiled window gets a 1.5 px accent ring; the focused floating
   window gets the full shadow. Right-click opens the window menu (the
   real menu arrives in step 9; expose the request to the shell now).
   Update DecorationLayout and the Theme geometry constants.
8. Keys, exactly the spec's table: Super+Q opens Onyx (was Super+T, which
   goes away), Super+C closes (was Super+Q), Super+E opens Lattice,
   Super+F fullscreen, Super+Shift+Space tiling ↔ floating, Super+A Quick
   Settings and Super+N the centre (forwarded to the shell), Super tap and
   Super+R Start. Right Alt (evdev 100) also acts as Super.
9. crystal_shell_v1 additions: the layout mode (get and set, so the
   taskbar button, Quick Settings, Refract, and Start search can switch
   it), workspace occupancy, and panel-open requests for the keys above.
   Update the XML and the opcode test from step 2.

Acceptance: matches the web demo (layout toggle, keys, snap, swap, slide).
Damage covers only the old and new window rects during drags. An idle
session has no extra wakeups.
```

## 5. Shell: taskbar, Start, Quick Settings

```text
Goal: replace the top bar and dock in crystal-shell with the spec's
taskbar, and rebuild Start and Quick Settings, all as crystal-ui widgets.
Port the shell onto the crystal-ui run loop (one loop, one tree per
surface). Add any widget you need to crystal-ui. Delete bar.rs, dock.rs,
and ui.rs's Painter when nothing uses them.

Build:
1. Taskbar: floating 8 px from the bottom and sides, 48 px high, 16 px
   radius, glass, shadow, 64 px bottom reserve (update
   initial_window_size and the Theme constants: no top bar, no dock). A
   three-column grid with equal left and right columns. Left: the
   workspace switcher (1–5 plus occupied or active higher ones, 24 px
   pills, 36 px accent pill for the active one, occupied dots, scroll to
   switch), a 1px divider, and the layout button (diagram icons). Centre:
   Start (the Crystal logo, 22 px) and app glyphs in 44×40 cells with
   running and focused indicators; click, middle-click, and right-click
   behave as in the spec. Right: the status button and the clock button
   (time over short date, unread badge on its left).
2. Start: move the search state out of the compositor (inner.rs keeps
   only the Super tap; the shell takes keyboard focus while Start is
   open). 600 px wide, 8 px above the taskbar, 18 px radius. Search
   groups apps, settings actions (including "Use tiling layout" /
   "Use floating windows"), and recent files, with arrow keys and Enter.
   The 6-column pinned grid, the 2-column recent list, the user, and the
   power menu (Lock, Sleep, Restart, Shut down).
3. Quick Settings (plan/tray_widgets_design_spec.md), opened by the status
   button or Super+A: four toggle tiles, brightness and volume sliders,
   the Tiling/Floating radio cards (hidden on phones), battery line,
   settings and power. Wi-Fi, Bluetooth, volume, brightness, Do not
   disturb, and Power saver share state with Refract through
   crystal-config, watched with crystal_sys::watch.
4. Move pulse.rs to crystal-ui::pulse so Refract's Sound page shares it.
   Status values come from event sources: inotify on config, PulseAudio
   subscribe events, and power_supply/backlight uevents through a new
   crystal-sys netlink uevent API (lib.rs, linux, luna stub, parity test,
   PORTING.md). Anything without an event source is sampled at most once
   a minute.
5. The clock wakes once a minute, on the minute.
6. Replace the debug flags --open-launcher and --open-tray-popup with
   --open start|quick-settings (step 6 adds centre, step 7 switcher) so
   goldens can capture each panel.

Widgets added to crystal-ui: Popover, Toggle tile, Slider, RadioCards,
Badge, Search field, Grid of tiles.
Acceptance: pixel-compare against the web demo at 1080p on Aurora and
Midnight. Zero wakeups between clock minutes.
```

## 6. Notifications

```text
Goal: replace notify.rs's top-right card stack with the spec's
notifications: one banner at the top centre and the notification centre.
The D-Bus service already exists in crystal-ui::dbus.

Build:
1. The banner: top centre, 10 px from the edge, 380 px, 20 px radius,
   glass, 30 px app glyph, app name, "now", bold title, two-line body.
   One deadline timer (3/5/8 s from config, default 5). Hover pauses it.
   Swipe up or ✕ dismisses it to the centre, and a click opens the app
   and removes it. A new banner replaces the current one, which goes to
   the centre. Do not disturb sends notifications straight to the centre
   and counts them on the badge. 280 ms enter, 220 ms exit.
2. The centre, from the clock button or Super+N: 420 px, 26 px radius,
   glass, light scrim; large clock (52 px light) and date, a Do not
   disturb pill, Clear all, and app groups that collapse into stacks and
   expand ("N more from App", "Show less", "Clear"). The empty state is a
   bell and "No notifications". Opening it clears the badge. Relative
   times are computed when it opens, with no ticking.
3. History bounded at 50, text only. Per-app allow switches (from Refract)
   drop notifications without waking the shell's UI. Notify bursts
   coalesce into one wakeup.
4. Add --open centre for goldens.

Acceptance: no per-frame work while a banner waits. A 20-notification
burst costs one banner surface. Matches the web demo.
```

## 7. Phone layout

```text
Goal: implement "Phone layout" from the spec for outputs narrower than
640 logical px. Test it nested with crystal-comp --fixed-size at a phone
size (e.g. --fixed-size 390x844).

Build:
1. No workspaces and no floating. One full-screen app at a time with no
   title bar and no radius. Super+1..9, Super+V, and Super+Shift+Space do
   nothing. The desktop's workspace and layout choices are kept for
   larger screens.
2. Status strip (36 px, glass): time and unread count on the left (opens
   the centre), Do not disturb, Wi-Fi, and battery on the right (opens
   Quick Settings).
3. Home screen with the dock (56 px, 22 px radius). The dock slides away
   (220 ms) and the home bar (134×5 in a 24 px strip, text at 70%)
   appears while an app is in front. Panels span the width minus 8 px.
4. Home bar gestures: short swipe up (24–140 px) goes home, a long swipe
   or tap opens the switcher, a sideways swipe (> 60 px) moves to the
   previous or next app. The app follows the finger. Super+Tab toggles
   the switcher.
5. Switcher: cards from each app's last frame (66% of the width, 22 px
   radius), scaled once on open and freed on close. Tap opens, swipe up
   closes, Escape returns, arrows/Enter/Delete from the keyboard.
6. crystal-ui reports Compact to apps so they switch to their phone
   layouts.
7. Add --open switcher and --open home for goldens.

Acceptance: matches the web demo with ?res=phone. Nothing in the switcher
redraws live.
```

## 8. Onyx on crystal-ui

```text
Goal: move crystal-onyx off client::Canvas (bitmap text, literal colors)
onto crystal-ui and the new look (plan/onyx_design_spec.md). Keep the PTY,
the bounded terminal state, and find.

Build:
1. A terminal grid widget in Onyx (terminal-specific, so it may live in
   the app), drawn in Geist Mono with the accent block cursor. Terminal
   ANSI colors come from the adaptive palette (Onyx spec, "Typography &
   Colors").
2. Terminal glass: the one exception to the reading layer. The whole
   window is the window color at 72% over glass (glass region kind onyx),
   with no title-bar divider.
3. Tabs as floating glass pills, hidden with one tab. Ctrl+Shift+T,
   middle-click to close. The scrollback overlay scrollbar auto-hides.
4. Keep the PTY in the main loop through App::sources(). Scrollback is
   bounded at 10,000 lines. Redraw at most once per frame, damage only
   changed rows.

Widgets added to crystal-ui: Tabs (pill style), the overlay Scrollbar.
Budget: ≤ 12 MB resident with one tab, excluding window buffers.
```

## 9. Menus and overlays

```text
Goal: add the shared menu system and overlays to crystal-ui, exactly as in
the spec's "Context menus" section and the web demo.

Build:
1. MenuSpec { title, subtitle, icon, strip, items } with actions (label,
   glyph, shortcut, checked, disabled, danger, in_strip), submenus, and
   separators.
2. ContextMenu (desktop): glass, 14 px radius, 6 px padding, 220–320 px
   wide; the 44×34 icon strip with shortcut tooltips; 32 px rows; flyout
   submenus that flip when there is no room; kept 8 px inside the screen.
   Strip actions are never repeated as rows, and empty dividers collapse.
3. ActionSheet (compact): rises from the bottom (260 ms) over a 30% scrim,
   with a header, 60 px strip buttons, grouped 50 px rows (icon on the
   right), a back row for submenus, and a separate Cancel.
4. Long-press opens the compact form and swallows the following tap.
5. Dialog (the Properties card, 340 px), Tooltip, OSD toast.
6. The Drawer (slides from the left, scrim, 280 px or 80%) and the
   PushStack (iOS list → detail with a back button).
7. Use it in the shell: the window menu (from step 4), the taskbar app
   menu, and the desktop menu (replacing popover.rs's three fixed items;
   Lattice's desktop mode takes the desktop menu over in step 10).

Acceptance: the same MenuSpec renders both forms. Goldens for both on both
sides. Keyboard navigation through menus.
```

## 10. Lattice on crystal-ui

```text
Goal: rebuild crystal-lattice on crystal-ui per plan/lattice_design_spec.md
and the web demo. Keep its freedesktop Trash and tab logic; replace the
drawing.

Build:
1. Layout: Places sidebar on full window glass (Home, Desktop, Documents,
   Downloads, Pictures, Trash, plus pinned places with a star), toolbar
   with the breadcrumb pill and New folder, page whitespace on window
   page (55–60% frosted). Attached tabs below the title bar, hidden with
   one tab (Ctrl+T, middle-click a folder, "Open in new tab").
2. One bubble holding Folders and Files sub-groups with Windows 11
   headers (chevron, name, count, rule, collapsible). Never split by
   extension. Grid and list views. Sort by name or date modified.
3. Context menus through MenuSpec, exactly the spec's "Menus" table: file,
   folder background, places, and Trash variants. Clipboard (cut, copy,
   paste with unique names, cut items drawn at 50%), in-place rename (new
   items start in rename), Trash that remembers origins with Restore,
   Compress to ZIP, Copy path, Add to Places, Properties.
4. Keyboard: Enter, F2, Delete, Ctrl+C/X/V, Ctrl+Shift+N, Ctrl+Shift+C,
   Alt+Enter.
5. Phone: the Places drawer (menu button and edge swipe), tap to open,
   long-press action sheets.
6. Desktop mode: a borderless instance on the desktop layer showing
   shortcuts and ~/Desktop, with icon sizes, sort, show/hide, and the
   desktop menu (moved from the shell). Labels on the wallpaper use text
   with the opposite-tone halo.
7. Filesystem access through crystal-sys (listing, rename, move, and
   watch::DirectoryWatcher for live updates). Compress to ZIP writes
   stored or deflate entries itself (no zip crate).

Widgets added to crystal-ui: GridView, ListView, SubGroup, Breadcrumb,
Tabs (attached), inline rename field.
Budget: ≤ 16 MB resident in a 1,000-entry folder, excluding window
buffers. Zero wakeups when idle. inotify replaces polling.
```

## 11. Refract on crystal-ui

```text
Goal: rebuild crystal-refract's window on crystal-ui per
plan/settings_design_spec.md and the web demo: 21 pages, a macOS layout on
desktop, an iOS layout on phones. Keep the atomic command-line config
editor working.

Build:
1. Desktop: a 220 px sidebar with search, an account card, and grouped
   categories (Font Awesome glyph in the category color, accent fill when
   selected). The content has a toolbar with back/forward and the page
   title, then a bubble layout with groups, rows, footnotes, and heroes.
2. Phone: a PushStack list (large title, search, account, grouped rows
   with chevrons) pushing detail pages with "‹ Settings".
3. All 21 pages from the spec, with every control. Wire real backends
   where an event source exists:
   - Wi-Fi: the wpa_supplicant control socket (the shell's status.rs
     already reads it; move it to crystal-ui so both share it). Scan only
     while the page is open.
   - Network: links and addresses through a new crystal-sys
     rtnetlink API.
   - Bluetooth: BlueZ over crystal-ui::dbus, only while the page is open.
   - Sound: crystal-ui::pulse (moved in step 5).
   - Brightness: the backlight class through crystal-sys.
   - Battery: power_supply uevents (step 5's crystal-sys API).
   - Date & time, language: config plus the system clock.
   Settings without a backend yet read and write crystal-config and show
   their value. Add each new OS API to crystal-sys (lib.rs, linux, luna
   stub, parity test, PORTING.md).
4. Desktop & Windows switches the layout mode through crystal_shell_v1
   and reads "Window layout: Full screen" on phones. Wallpaper picks the
   six wallpapers or a file; thumbnail text follows each wallpaper's own
   brightness. About carries the Font Awesome attribution.
5. Shared state with Quick Settings and the taskbar through crystal-config
   with inotify. No polling.
6. Accessibility settings feed theme scaling (text size, bold), reduce
   transparency (glass off), and reduce motion.

Widgets added to crystal-ui: Group/Row/Footnote/Hero, Switch, Select,
Segmented, Swatches, Gauge (with the 45–55% band), UsageBar,
SegmentedBar, SignalBars, Sidebar, Toolbar.
Budget: ≤ 12 MB resident, excluding window buffers. Pages build lazily.
Only the visible page exists in the tree.
```

## 12. Beryl, the notes app

```text
Goal: add crates/crystal-beryl, the plain-text notes editor shown in the
web demo (glyph pen-to-square, color #f0a01c). Add it to the workspace
members and to the shell's built-in and pinned apps.

Build:
1. A window with the reading-layer text area (Geist 13.5 px), a 30 px
   title bar showing "file — Beryl", and open/save through crystal-sys.
2. TextArea in crystal-ui: caret, selection by mouse and keyboard, word
   and line motion, clipboard through client.rs, undo/redo (100 steps),
   soft wrap, and scrolling that keeps the caret visible.
3. Autosave 1 s after the last keystroke (one deadline, cancelled by the
   next keystroke) and a "Note saved" notification only when the user
   asks.
4. Phone: full screen with no chrome beyond the app.

Widgets added to crystal-ui: TextArea (full), TextField sharing its
editing core.
Budget: ≤ 10 MB resident with a 1 MB file. A blinking caret is the only
idle timer, and it stops after 10 s without input and in power saver.
```

## 13. Acceptance: idle, memory, goldens, contrast, damage

```text
Goal: extend crystal-acceptance (today: nested-frame goldens at 800×450
and 1280×720, --audit-lock, portability checks) so the design's promises
are checked on every change. It drives the binaries; keep it free of
dependencies on the other crates.

Build:
1. Idle: start a nested session with every app open, wait 10 s with no
   input, and fail on any compositor, shell, or app wakeup beyond the
   clock minute (voluntary_ctxt_switches from /proc, as in CLAUDE.md).
2. Memory: read each process's RSS and compare it with the spec's ceiling
   (64 MB + 64 MB × screen pixels ÷ 1080p for crystal-comp plus
   crystal-shell) and the per-app budgets below.
3. Goldens: capture the desktop (tiling and floating), Start, Quick
   Settings, the centre, a banner, a context menu, an action sheet,
   Lattice, Refract (three pages), Onyx, Beryl, and the phone switcher, on
   Aurora and Midnight, at 1280×720, 1920×1080, and phone size, using the
   --open flags from steps 5–7. Compare against stored images.
4. Contrast: walk every crystal-ui tree (a debug dump over a test-only
   flag) and fail if any text color sits on the wrong side of 0.5
   luminance for its surface (spec "Adaptive look", step 5).
5. Damage: drag a window for 60 frames and fail if damage exceeds the old
   and new rectangles (use --damage-overlay data, not pixels).

Acceptance: all checks run with cargo run -p crystal-acceptance and in CI.
```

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
