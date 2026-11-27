# Tiling mode visual bugs

Date: 2026-11-20
Scope: Crystal Desktop compositor (`crates/crystal-comp`), UI framework
(`crates/crystal-ui`), Refract settings app (`crates/crystal-refract`), and the
web reference (`web-demo/`).
Build: debug binaries from `LunaOS/target/debug`, no source changes made.

Tiling was enabled with `preferences.window_layout = "Tiling"` in
`$XDG_CONFIG_HOME/crystal/config.json`, then apps were captured in a nested
session at 1280×720 and 1920×1080 with animations off.

## Summary

| # | Severity | Area | Bug |
|---|---|---|---|
| 1 | High | Compositor | Window titles paint above notifications, panels, and other windows |
| 2 | Medium | Compositor | Titles are not clipped to the title bar; long titles are hard-cut |
| 3 | Medium | Compositor | Client-decorated tiles lose focus ring, shadow, and rounded corners |
| 4 | Low | Compositor | `Super+V` on a tile jumps instead of gliding |
| 5 | Low | Web demo | Focused tile loses the top rim |
| 6 | Low | Web demo | Fullscreen from tiling keeps title bar and accent ring |
| 7 | Low | Both | Dwindle rounding can steal 1px from an outer gap |
| R1 | High | Refract | Fixed 220px sidebar leaves a 38px content column in a 308px tile |
| R2 | High | Refract | Content paints outside its card and is cut mid-glyph |
| R3 | Medium | Refract | Toolbar page title collapses to one clipped glyph |
| R4 | Medium | Both | No minimum window size; tiles can be narrower than the sidebar |
| R5 | Medium | Framework | Breakpoints come only from the output, never the window width |

## Status (2026-11-27)

- Fixed: 1 (titles are clipped to the uncovered part of their title bar),
  2 (titles are clipped to their column and cut with a measured ellipsis),
  3 (focused client-decorated tiles get the accent ring; they stay square
  with no server shadow), 4 (floating a tile glides), 7 (dwindle and snap
  rectangles round edges, not sizes, in the compositor and the demo),
  5 (focused demo windows keep the top rim), 6 (demo fullscreen drops the
  title bar, ring, and shadow).
- Open: R1–R5 (no minimum window size, output-only breakpoints).

## 1. High — window titles render above shell overlays

All window title labels are collected and drawn after the scene, including
after the cursor. Their only clip is the damage rect, so a tile title can paint
inside a notification banner, a panel, or a floated window.

Evidence: two-window tiling with a test notification. The Lattice title is
drawn inside the notification body.

![Title inside notification](images/title-bleed-notification.png)

![Zoom](images/title-bleed-notification-zoom.png)

Code: `crates/crystal-comp/src/desktop.rs:679`, `:717-731`,
`:1055-1073`.

Fix direction: draw each title with its window inside `compose`, or cull labels
occluded by higher layers.

## 2. Medium — titles are not clipped to the title bar

Available width is estimated as `available / 7` characters
(`desktop.rs:1055-1073`), then text is painted with only the damage clip
(`:720-722`). Long titles are cut without an ellipsis.

Reproduced in a 149px Refract tile: the compositor chrome reads
`Refract —` with a hard cut (see image in R4).

## 3. Medium — client-decorated tiles lose ring, shadow, and radius

For client-decorated apps `has_chrome()` is false, so:

- radius becomes 0 (`desktop.rs:1142-1146`)
- the focused accent ring is not drawn (`:1256-1266`)
- `has_bare_shadow()` excludes tiled windows (`:150-152`)

The result is flat, square, focus-less GTK/Chromium tiles next to 12px-radius
server-decorated tiles. The spec requires a 1.5px accent ring on the focused
tiled window (`plan/ui_design_spec.md:507-509`).

## 4. Low — `Super+V` on a tile jumps instead of gliding

`toggle_window_float` relayouts with the window already floated, and glides are
created only for windows that remain tiled
(`crates/crystal-comp/src/wm.rs:1411-1449`). The float target applies
immediately; un-floating glides. The web demo animates both over 200ms.

## 5. Low — web demo drops the top rim on a focused tile

The focused tiled selector replaces the whole `box-shadow`, deleting
`inset 0 1px 0 var(--rim)` that unfocused tiles have
(`web-demo/style.css:333-339`). The compositor keeps the rim
(`desktop.rs:1656-1663`). The top edge darkens on focus in the demo only.

## 6. Low — web fullscreen from tiling keeps chrome

The accent selector tests only the layout and `.is-float`, so a `.flat`
fullscreen window still matches (`web-demo/style.css:334,339`). The title bar
and controls stay visible. The compositor removes all chrome in fullscreen.

## 7. Low — dwindle rounding can steal 1px from a gap

`round_rect` rounds origin and size independently
(`crates/crystal-comp/src/wm.rs:344-376`). At odd usable widths the last tile's
edge can round one pixel into the 10px outer gap. Same pattern in
`web-demo/app.js:415-427`.

## R1. High — Refract keeps a 220px sidebar in a 308px tile

The sidebar is hard-coded at 220px
(`crates/crystal-ui/src/widgets/settings.rs:184-193`) and the desktop layout is
chosen whenever the output is not a phone
(`crates/crystal-refract/src/gui.rs:532-601`). The body adds 24px of padding on
each side (`gui.rs:581-587`).

At 1280×720, Hyprland-style dwindle produces 308px-wide tiles from the fourth
window onward. The content column becomes `308 - 2 - 220 - 48 = 38px`.

Measured in the capture:

| Tile | Detail pane | Content column |
|---|---|---|
| 468×246 (5 windows at 1920×1080) | 246 | 198 |
| 308×318 (4 windows at 1280×720) | 86 | 38 |
| 308×154 (5 windows at 1280×720) | 86 | 38 |
| 229 wide (6 windows at 1920×1080) | 7 | 0 |
| 149×154 (8 windows at 1280×720) | 0 | 0 |
| 70×72 (8 windows at 1280×720) | 0 | 0 |

At 308px the sidebar consumes 71% of the window. At 149px the detail pane is
gone and only a slice of the sidebar remains.

![Refract tile 308×154, five windows](images/refract-tile-308x154.png)

The compact phone layout exists (`gui.rs:534`) but is keyed to the output size,
so it never applies to a narrow window.

## R2. High — content paints outside its card and is cut mid-glyph

The content group renders as a 38px-wide white pill. Labels and controls are
painted past the card edge and cut at the window edge:

- `Wallpaper brightness` → `Wallpap`
- `Accent colour` → `Accent`
- `87% · clear glass, dark text` → `Gas s`
- the `Appearance / Adaptive` segmented control becomes an empty pill with a
  1px dash
- the accent swatches crop to three slivers

![Refract tile 308×318](images/refract-tile-308x317.png)

Cause: labels default to no-wrap with no ellipsis
(`crates/crystal-ui/src/text.rs:101-103`), text paint uses the rect width only
as a wrap limit and does not clip (`crates/crystal-ui/src/widgets/label.rs:132-163`),
and `Box` containers paint children with the parent clip rather than their own
rect (`crates/crystal-ui/src/layout.rs:1397-1401`).

The wallpaper page is worse: its preview is fixed at 192×90
(`settings.rs:565-573`) and collapses to a sliver in the same column.

## R3. Medium — toolbar page title collapses to one glyph

`Appearance` renders as a single clipped `A`. Back and forward buttons
(28 + 28), the gap, and 12px padding consume the 86px rail before the title.
Ellipsis is enabled in `toolbar` (`settings.rs:219-246`) but the title never
receives a visible width.

## R4. Medium — no minimum window size

- The compositor's minimum tile is 162px wide
  (`crates/crystal-comp/src/wm.rs:22-25`).
- Neither `crystal-ui` nor Refract calls `set_min_size`.
- The sidebar alone is 220px, so a legal tile can be narrower than the sidebar.

At eight windows, one Refract tile is 149×154 and another is 70×72. Both show
only the title bar and a sidebar sliver; the content pane does not exist.

![Eight windows at 1280×720](images/refract-eight-windows-1280.png)

At this size the compositor title bar also hard-cuts `Refract — Settings` to
`Refract —` (see bug 2).

## R5. Medium — breakpoints come only from the output

`crystal-ui` has one breakpoint source: the compositor's output-wide
`crystal_theme_v1` layout event
(`crates/crystal-ui/src/client.rs:2367-2377`,
`crates/crystal-ui/src/lib.rs:651-654`). The flag is set from the phone state
(`crates/crystal-comp/src/inner.rs:1004`). There is no surface-width
breakpoint and no container query, so apps cannot adapt to their own window.

## Web demo parity

The demo breaks the same way, with different symptoms:

- `.ref` hard-codes `grid-template-columns: 220px 1fr`
  (`web-demo/style.css:741`).
- `.ref-bar h2` has no ellipsis or overflow rule (`style.css:762`).
- `.ref-main` uses `overflow: auto` with 24px padding (`style.css:763`), so a
  narrow tile grows a horizontal scrollbar instead of clipping.
- `.wall-big` is fixed 140px with `flex: none` (`style.css:770`), forcing
  horizontal overflow.

## Verified clean

- Dwindle rectangles for 4, 5, and 8 windows match pixel measurements exactly:
  10px gaps, right edge at 1269, bottom flush to the work area.
- Refract at 468px wide (5 windows at 1920×1080) is usable: toolbar title,
  segmented control, sliders, and swatches fit; only vertical scrolling is
  needed.

![Five windows at 1920×1080](images/tiling-five-windows-1920.png)

- Two-window tiling at 1280×720 renders both tiles correctly.

![Two windows](images/tiling-two-windows-1280.png)

- Five-window tiling at 1280×720: gaps and stacking are correct; only the
  Refract content breaks.

![Five windows at 1280×720](images/tiling-five-windows-1280.png)

## Coverage gap

No golden covers multiple tiled windows or a narrow Refract tile.
`desktop-tiling` is byte-identical to the `beryl` golden (same MD5), so none of
findings 1-3 or R1-R4 are regression-guarded.

## Reproduction

```sh
B=<repo>/target/debug
export HOME=/tmp/crystal/home XDG_CONFIG_HOME=/tmp/crystal/config \
       XDG_DATA_HOME=/tmp/crystal/data \
       CRYSTAL_FONT=/usr/share/fonts/TTF/DejaVuSans.ttf \
       CRYSTAL_MONO_FONT=/usr/share/fonts/TTF/DejaVuSansMono.ttf \
       DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/x \
       PULSE_SERVER=unix:/nonexistent/x
$B/crystal-comp --backend nested --fixed-size 1280x720 --no-animations \
  --capture out.ppm --capture-delay-ms 2500 --exit-after-capture \
  --deterministic \
  --debug-app $B/crystal-beryl --debug-app $B/crystal-lattice \
  --debug-app $B/crystal-onyx --debug-app $B/crystal-refract
```

Set `preferences.window_layout` to `"Tiling"` in
`$XDG_CONFIG_HOME/crystal/config.json` first. The headless backend produced a
blank frame; use `--backend nested`.
