# Crystal Desktop — UI/UX Design Specification ("Crystal Glass")

This spec is the source of truth for Crystal's look, layout, and behavior.
When code and spec disagree, fix whichever one is wrong. Do not let them
drift apart.

## Goal

Crystal should look like a current desktop and run within a 2005 machine's
budget. Priorities are ranked as in `CLAUDE.md`:

1. **Energy.** An idle desktop costs zero CPU wakeups.
2. **Memory.** Every resident buffer must be needed.
3. **Looks.** Frosted glass, rounded corners, and calm motion.

When a visual idea costs energy or memory, the design changes, not the
budget. Each section below says how it stays cheap.

## Design language

- **Frosted glass** in the spirit of Apple's Liquid Glass: translucent
  surfaces that blur and saturate whatever lies beneath. Each surface has a
  bright specular rim on its top edge, a faint inner edge, a slightly darker
  bottom edge, and a soft drop shadow. The glass carries the personality, so
  the content can stay calm and legible.
- **Fully adaptive, no light or dark mode.** The wallpaper decides the
  look. Bright wallpapers get clear glass and dark text, dark wallpapers get
  smoked glass and light text, and everything in between is derived from
  the wallpaper's brightness (see [Adaptive look](#adaptive-look)).
- **Windows 11 shapes:** rounded corners everywhere, a taskbar with its apps
  centered, a Start menu above it, and window controls on the right.
- **Hyprland behavior:** numbered workspaces, dwindle tiling, and Hyprland's
  default keybindings.
- **iOS notifications:** banners drop in at the top center, wait a few
  seconds, then move into a notification centre that slides down from the
  top.
- **iOS phone navigation:** on phone-sized screens, apps run full screen.
  A home bar at the bottom edge leads to the home screen and a card-based
  app switcher. Phones have no workspaces.
- Sentence case everywhere. No all-caps labels.

## Logo

The Crystal logo is a crystal: a hexagonal crystal point seen from the
front, with a pointed top and bottom and six flat facets lit from the top
left.

```
        ▲            facet fills (accent = A)
      ╱ │ ╲            1 top left       A 28% + white
    ╱ 1 │ 2 ╲          2 top right      A 50% + white
   │    │    │         3 body left      A 68% + white
   │ 3  │  4 │         4 body right     A
   │    │    │         5 bottom left    A 85% + black
    ╲ 5 │ 6 ╱          6 bottom right   A 70% + black
      ╲ │ ╱
        ▼
```

- **Geometry (24-unit grid):** top point (12, 1.5), shoulders (4.5, 7) and
  (19.5, 7), waist (4.5, 16.5) and (19.5, 16.5), bottom point (12, 22.5). The
  center ridge runs from (12, 9) to (12, 18).
- **Color:** every facet is derived from the accent, so the logo follows
  the user's accent color. The shipped icon files use system blue:
  `#b9d3fb`, `#86b2f4`, `#5c95ef`, `#0a66e8`, `#0957c6`, `#0747a3`.
- **Sizes:** 22px on the Start button, 20px beside the wordmark, 16px as
  the favicon or app-list icon. It is drawn flat, with no outline, glow, or
  gradient inside a facet, so it stays crisp at small sizes and costs only
  six filled polygons to draw.
- **Wordmark:** "Crystal" in the UI face, semibold, set to the right of the
  logo with an 8px gap.

## Supported screens

Crystal lays out in logical pixels and scales to the panel.

| Class | Physical | Scale | Logical layout | Layout mode |
|---|---|---|---|---|
| Phone (portrait) | 1170×2532 (typical) | 300% | 390×844 | Phone |
| 720p laptop | 1280×720 | 100% | 1280×720 | Desktop |
| 1080p laptop | 1920×1080 | 100% | 1920×1080 | Desktop |
| 1440p | 2560×1440 | 125% | 2048×1152 | Desktop |
| 4K | 3840×2160 | 200% | 1920×1080 | Desktop |

- The minimum desktop size is 1280×720 logical. Each screen can be up to
  4K (3840×2160). Crystal drives one screen at a time for now; see
  [Multiple screens](#multiple-screens).
- **Phone mode** applies whenever the logical width is below 640px. It
  changes the layout, not the visual language (see [Phone layout](#phone-layout)).
- Scale factors are whole or quarter steps (100, 125, 150, 200, 300%) so
  that glyph and icon caches stay small and reusable. Apps keep another
  compositor's fractional scale exactly (in 120ths, such as 120%), so their
  buffers are never resampled.

## Color tokens

| Token | Bright side (clear glass) | Dim side (smoked glass) |
|---|---|---|
| `glass` (body tint over blur) | `rgba(255,255,255,0.46)` | `rgba(28,30,40,0.48)` |
| `glass hi` (top of the gradient) | `rgba(255,255,255,0.72)` | `rgba(60,64,80,0.55)` |
| `glass strong` (no-blur fallback) | `rgba(248,249,252,0.86)` | `rgba(30,32,42,0.86)` |
| `rim` (top highlight, 1px) | `rgba(255,255,255,0.95)` | `rgba(255,255,255,0.22)` |
| `edge` (inner border, 1px) | `rgba(20,30,60,0.11)` | `rgba(255,255,255,0.11)` |
| `shade` (bottom inner edge, 1px) | `rgba(20,30,60,0.06)` | `rgba(0,0,0,0.25)` |
| `shadow` | `rgba(24,32,64,0.18)` | `rgba(0,0,0,0.45)` |
| `hover` | `rgba(20,30,60,0.07)` | `rgba(255,255,255,0.09)` |
| `press` / selected | `rgba(20,30,60,0.12)` | `rgba(255,255,255,0.15)` |
| `window glass` (frame, title bar, sidebars) | `rgba(246,247,250,0.50)` | `rgba(26,27,34,0.52)` |
| `window read` (text areas) | `rgba(250,251,253,0.92)` | `rgba(22,23,29,0.92)` |
| `window page` (whitespace of bubble layouts) | `rgba(250,251,253,0.15)` | `rgba(22,23,29,0.15)` |
| `window panel` (text bubbles) | `rgba(252,252,254,0.86)` | `rgba(32,33,41,0.86)` |
| `window` (solid fallback) | `#f6f7fa` | `#1c1d23` |
| `window 2` (solid fallback for panels) | `#eceef3` | `#25272f` |
| `text` | `#15171c` | `#f2f3f6` |
| `text 2` (secondary) | `#4f5462` | `#b4b8c3` |
| `text 3` (disabled, hints) | `#676c75` | `#8d919c` |
| `accent` (configurable) | `#0a62e0` | `#4c96ff` |
| `on accent` (text on accent fill) | `#ffffff` | `#06142b` |
| `close hover` | `#c42b1c` | `#c42b1c` |
| `ok / warn / error` | `#127a3e / #a85500 / #c2271e` | `#3ad07a / #ffad33 / #ff5c50` |

Crystal picks one side from the wallpaper (see [Adaptive look](#adaptive-look)).
The table gives each side's values when the wallpaper is far from the
middle. The glass, window, and card tokens then shift toward the middle as
the wallpaper does. Everything else is fixed per side.

The config `accent` value replaces the side's accent. Text on a custom
accent is white. The shipped accent presets are system blue,
violet `#7b5cff`, rose `#d9407a`, amber `#e0702a`, jade `#16a072`, and
graphite `#5b6474`.

There is no appearance setting. To change the look, change the wallpaper.

## Glass material

A glass surface is drawn in this order:

1. **Backdrop:** blur what lies beneath the surface (config `blur`, default
   28px radius), boost saturation by 1.7×, and composite the result only
   where the surface is opaque. A shell surface's alpha is its shape mask.
2. **Tint:** fill the shape with a vertical gradient from `glass hi` at the
   top to `glass` at 46% of the height, then flat `glass`.
3. **Edges:** a 1px `rim` line along the top inside edge, a 1px `edge`
   outline, and a 1px `shade` line along the bottom inside edge.
4. **Shadow:** offset 0/12, blur 32, spread −8, `shadow` color. Only
   floating surfaces get one.

With blur off (`blur: 0`, `--no-blur`, or power saver), step 1 is skipped
and the fill becomes flat `glass strong`.

### Adaptive look

Crystal has no light or dark mode. Every color is derived from the
wallpaper, and every value is computed when the glass cache is rebuilt
(wallpaper or output change), never per frame.

**1. Measure.** The compositor computes the mean luminance `L` (0 to 1) of
the glass cache (the ¼-scale blurred wallpaper) under each surface.

**2. Pick a side.** `L` above 0.5 selects the **bright side**: clear glass
and dark text. Below 0.5 selects the **dim side**: smoked glass and light
text. The switch has hysteresis. Crystal moves to the dim side only below
0.45 and back to the bright side only above 0.55, so a wallpaper near the
middle never makes the look flicker.

**3. Tint toward the middle.** `k` measures how close the wallpaper is to
the middle: 0 when far from it, 1 at it.

- bright side: `k = clamp((0.85 − L) / 0.35)`
- dim side: `k = clamp((L − 0.15) / 0.35)`

As `k` rises, the glass tint shifts color and gains a little opacity, so
text keeps its contrast over mid-brightness wallpapers:

| Token | Bright side, k = 0 → 1 | Dim side, k = 0 → 1 |
|---|---|---|
| `glass` | `white` → `rgb(236,241,250)`, α 0.46 → 0.60 | `rgb(28,30,40)` → `rgb(50,53,66)`, α 0.48 → 0.62 |
| `glass hi` | `white` → `white`, α 0.72 | `rgb(60,64,80)` → `rgb(80,84,100)`, α 0.55 |
| `window glass` | `rgb(246,247,250)` → `rgb(234,239,248)`, α 0.50 → 0.64 | `rgb(26,27,34)` → `rgb(46,48,58)`, α 0.52 → 0.66 |
| `window page` | `rgb(250,251,253)` → `rgb(236,241,250)`, α 0.15 → 0.27 | `rgb(22,23,29)` → `rgb(40,42,50)`, α 0.15 → 0.27 |

**4. Shade the cards from the backdrop.** Crystal composites the glass
layers over `L` to get the brightness `B` that text actually sits on.
Bubbles (`window panel`) and reading layers (`window read`) take their
brightness from `B`, with a slight cool tint
(`grey(v) = [clamp(x - 3, 0, 255), x, clamp(x + 7, 0, 255)]` where
`x = round(v × 255)`):

- bright side: cards `B + 0.10` (between 0.80 and 0.97), reading layers
  `B + 0.14` (between 0.90 and 0.98);
- dim side: cards `B + 0.06` (between 0.14 and 0.36), reading layers
  `B − 0.02` (between 0.08 and 0.20).

Cards therefore sit one step off the frost around them and fit the shading,
while keeping contrast with the side's text.

**5. Every piece of text adapts.** No text color is fixed:

- text on glass, windows, and cards uses the side's `text` tokens;
- text straight on the wallpaper (desktop icon labels and their glyphs)
  samples the wallpaper luminance of each icon's own pixel area (recomputed
  only when the wallpaper changes) and uses that area's side `text` with a
  soft halo in the opposite tone (light halo on the bright side, dark halo on
  the dim side);
- text on an accent fill (the active workspace, badges, the selected
  sidebar row) uses `on accent`;
- text on a preview of another wallpaper (wallpaper thumbnails) follows
  that wallpaper's own brightness, not the desktop's.

Acceptance: every visible text element's color must fall on the correct
side of 0.5 luminance for the surface it sits on.

With blur off, or in power saver, the side still comes from the wallpaper,
but glass becomes the solid `glass strong`, windows the solid `window`,
and cards `window 2`.

### Keeping glass cheap

- **Blur the wallpaper once.** The default backdrop for shell glass is a
  cached copy of the wallpaper, blurred and stored at ¼ resolution (1/16 of
  the pixels). A Gaussian blur at 28px loses nothing at that scale. The
  cache is rebuilt only when the wallpaper or the output size
  changes. At 1080p it costs about 0.5 MB.
- **Live blur only where a window is underneath.** When a glass surface
  overlaps a window (a menu over an app, one window over another), that region
  is blurred live, also at ¼ resolution. The software renderer keeps each
  live region's ¼-scale source, so damage inside a region is grown only by
  the blur's reach (about 44 px at 28 px blur) and re-blurred there; the
  result is bit-identical to recomposing the region. A region that is new,
  has moved, or runs on the GPU is recomposed whole.
- **The taskbar never needs live blur.** Tiled and maximized windows stop
  above it, so in practice it always sits over the wallpaper.

### Windows are frosted

Every window is frosted glass by default, not only the shell. Text must
still be easy to read, so a window has two layers:

- **Window glass** covers the frame, the title bar, and sidebars. It is
  the full frost: the blur at 50–52% tint, with the `rim` highlight on the
  top edge.
- **Reading layer** sits behind body text: the file grid, settings pages,
  the terminal, and the editor. It adds a 92% tint on top of the window
  glass, so only about 4% of the backdrop shows through. That is roughly a
  tenth of the frame's frost, and never more than a fifth. The text area
  keeps a hint of the wallpaper's color, and nothing behind the window
  competes with the text.
- **Bubble layout** is for apps whose text sits in cards, such as Refract
  and Lattice.
  The page whitespace is `window page`, a light 15% tint on top of the
  window glass, so it reads as 55–60% frosted. The text goes in bubbles
  (`window panel`, 86% tint), which bring the area behind the text back to
  about the reading layer's density.

**Exception: Onyx.** The terminal keeps its classic see-through look: one
even layer of the `window` color at 72% over the blur, with no reading
layer and no line under the title bar. It is a little less legible than
other apps, which is acceptable for a terminal. Increase contrast and
Reduce transparency make it solid. Users can install another
terminal if they want something different. See `onyx_design_spec.md`.

Text contrast on the reading layer and in bubbles must meet WCAG AA (4.5:1 for body text)
against the brightest and darkest parts of every shipped wallpaper. If a
wallpaper fails, the reading tint goes up, not the text weight.

With blur off, or in power saver, all three window layers become the solid
`window` and `window 2` colors, and nothing is blurred.

## Icons

Icons are simple solid glyphs in the style of **Font Awesome**. They are
not tiles: there is no coloured rounded square behind an icon, no gradient,
and no gloss.

- **Icon set:** Font Awesome Free 6, Solid style (plus the Bluetooth glyph
  from its Brands set). The icons are CC BY 4.0, which is compatible with
  GPL-3.0. Attribution goes on Refract › About. Only the glyphs Crystal
  uses (about 40) ship, as SVG paths. Each is rasterized once per size into
  the bounded icon cache.
- **UI icons** (tray, menus, toolbars, Quick Settings, file types) take the
  current text color: `text`, `text 2`, or `on accent` on accent fills.
- **Other apps' logos:** on the taskbar and in Start search results, an
  app that is not Crystal's shows its own logo: the PNG its desktop entry's
  `Icon=` names (or its window app id), from the hicolor icon theme or
  `pixmaps` (through a theme's `icon-theme.cache` when it is current, so a
  lookup makes a few small reads rather than a `stat` per size and
  category; SVG and AppImage helpers are killed after 5 s), drawn 24px in
  the 26px (taskbar) or 28px (Start) box. A window's app id matches a
  desktop id exactly, or by its last dotted component only when one side
  has no dots and exactly one app matches. Logos
  are decoded once, when the app's first window opens or it appears in
  Start's first 24 results, kept at 48px or smaller, box-filtered to size,
  and capped at 48. Closing Start frees the logos only its results used. An app
  with no PNG logo shows the icon its window set for itself
  (`xdg_toplevel_icon_v1`: its pixels, or a stock icon name resolved the
  same way), else the generic window glyph. Crystal apps always use their
  glyphs below.
- **App and category icons** are one glyph in one color, with no
  background. Each base color below is adapted per side (`Tokens::icon_color`):
  darkened in linear RGB on the bright side (relative luminance capped at
  0.145) and lifted on the dim side (relative luminance at least 0.22) so
  every icon keeps strong contrast against clear and smoked glass:

| Item | Glyph | Color |
|---|---|---|
| Onyx | `terminal` | `text` |
| Lattice | `folder` | `#3d8bf2` |
| Refract | `gear` | `text 2` |
| Beryl | `pen-to-square` | `#f0a01c` |
| Opal | `opal` (Crystal's own: an oval opal with a glint over a landscape) | `#a855f7` |
| Appearance | `circle-half-stroke` | `text` |
| Desktop & Windows | `table-columns` | `text` |
| Wallpaper | `image` | `#17a2e6` |
| Notifications | `bell` | `#e5483e` |
| Crystal (system notifications) | `bell` | `accent` |
| Power (notifications) | `battery-three-quarters` | `#22a85a` |
| Network (notifications) | `wifi` | `#2f8ae6` |
| Displays | `display` | `#2f7cf0` |
| Battery | `battery-three-quarters` | `#22a85a` |
| About | `circle-info` | `text 2` |
| CPU (usage applet) | `microchip` | `text` |
| Memory (usage applet) | `memory` | `text` |

- **Sizes:** 20px glyph in a 26–28px taskbar cell, 30px in banners,
  notification cards, and Start, 14–15px in sidebars and title bars, and
  36px for file-grid items. Glyphs are centered in a square box so rows
  line up whatever the glyph's width.
- **Exceptions:** window controls (minimize, maximize, close) stay thin
  1.4px line glyphs, as on Windows. The Crystal logo is its own artwork
  (see [Logo](#logo)).
- **Tiling layout button and Quick Settings radio cards** use small
  diagrams, not icons.

## Typography

The UI face is **Geist** (SIL OFL), with Adwaita Sans, Cantarell, and the
system sans as fallbacks. The terminal face is **Geist Mono**, with
JetBrains Mono as a fallback. `CRYSTAL_FONT` overrides the UI face. Two
faces, a bounded glyph cache, and no other fonts in the shell.

| Token | Size / weight | Use |
|---|---|---|
| `micro` | 10px / 600 | unread badges, taskbar battery indicator |
| `caption` | 11px / 400 | timestamps, secondary taskbar text |
| `note` | 11.5px / 400 | footnotes, dense table cells (Quartz) |
| `small` | 12px / 400 | notification bodies, pills, taskbar clock, calendar |
| `body` | 13px / 400 | default text, menus, title bars |
| `label` | 13px / 600 | notification titles, section headers |
| `subhead` | 15px / 600 | dialog and popover headers, toolbars, compact action sheets, metric headlines |
| `title` | 20px / 600 | settings page titles |
| `heading` | 22px / 700 | Quartz page headers, hero figures |
| `clock` | 52px / 300 | notification centre clock |

Digits that change in place (the clock, battery, counters) use tabular
figures.

Sizes of files, disks, and memory are in binary units, written the IEC
way: `512 B`, `1.5 KiB`, `340 MiB`, `48.2 GiB`, with one decimal below
100 (dropped when it is `.0`). Every app uses `crystal_ui::format::
format_bytes`, so a file shows the same size in Lattice, the file chooser,
Beryl, Refract, and Quartz. The taskbar's memory applet keeps its tenth
(`5.0 GiB`) so its width holds still. Names in a folder sort in natural order, case
ignored (`file2` before `file10`), everywhere a folder is listed.

## Geometry

| Element | Value |
|---|---|
| spacing grid | 4px |
| window radius | 12px (0 when maximized, fullscreen, or on a phone) |
| taskbar radius | 16px (22px on phone) |
| popover radius (Start, Quick Settings) | 18px |
| notification centre radius | 26px |
| notification banner / card radius | 20px / 18px |
| button and field radius | 10px |
| tiling gaps | 10px outer, 10px between windows |

## Desktop layout

```
┌──────────────────────── banner (top center) ────────────────────────┐
│                         ╭──────────────╮                            │
│                         ╰──────────────╯                            │
│   windows (tiled or floating), workspace 1…9                        │
│                                                                     │
│ ╭─────────────────────────────────────────────────────────────────╮ │
│ │ ①②③④⑤ │ ▦     ▣ Start  apps…           Wi-Fi Vol Bat 84%  12:57 │ │
│ ╰─────────────────────────────────────────────────────────────────╯ │
└─────────────────────────────────────────────────────────────────────┘
```

There is no top bar. Removing it frees 32px of screen and removes a whole
surface to draw and keep in memory. The clock and status live in the
taskbar, and notifications use the top edge.

## Multiple screens

Planned for 1.0 (`roadmap_1_0.md`, Multi-Monitor & Display). This is the
intended design, recorded so that today's single-screen code does not
block it.

- Each screen has its own scale, wallpaper buffer, glass cache, and
  taskbar. Each taskbar shows that screen's workspaces and the clock. The
  status button and Start open on the screen they are clicked on.
- Workspaces follow Hyprland. Numbers are global, and each workspace lives
  on one screen. Super+1…9 focuses the workspace, wherever it is. A new
  screen opens on the lowest unused number.
- Focus follows the pointer between screens. Super+Shift+1…9 can move a
  window to a workspace on another screen.
- Banners and the notification centre appear on the screen that has focus.
  There is only one notification list.
- A screen that is off (idle blank, or a closed lid) draws nothing until it
  wakes.
- The memory ceiling grows with every screen (see
  [Efficiency budget](#efficiency-budget)).

## Taskbar

- Floats 8px above the bottom edge and 8px from each side. It is 48px high,
  with a 16px radius, glass, and a shadow. It reserves 64px at the bottom.
- The grid has three columns. Left and right take equal width, so the
  center group stays exactly centered (as on Windows 11).
- **Left:** the workspace switcher, a 1px divider, then the layout button.
  - The switcher shows workspaces 1–5, plus any higher workspace that is
    occupied or active. Each one is a 24px pill showing its number in
    `text 3`. An occupied workspace shows a 4px dot after the number. The
    active workspace is a 36px `accent` pill. Scrolling over the switcher
    moves to the next or previous workspace.
  - The layout button shows the current mode's icon (three tiles, or two
    overlapping windows). Clicking it toggles between tiling and floating.
- **Center:** the Start button (the Crystal logo, 22px; see [Logo](#logo)),
  then pinned apps, then running apps that are not pinned. Pins are
  `taskbar_pins` in `config.json`, in order: app ids (Onyx, Lattice,
  Refract, Beryl by default) or absolute paths of program files, which
  start through the same runners as Lattice (`crystal_ui::runner`). Pins
  whose app or file is gone are hidden. A window joins a program pin when
  the file name starts with the window's app id (`obsidian` for
  `Obsidian-1.5.AppImage`). A program that must be confirmed first opens
  in Lattice (`crystal-lattice --run`), which asks.
  Each item is a 44×40 cell around a 26px icon tile.
  - Running indicator: a 6×3 pill 3px above the bottom edge, in `text 3`.
    The focused app's indicator grows to 16×3 and turns `accent`. An app
    with a window that asked for the focus without the user's say-so
    (`xdg_activation_v1` without a token from the user's input) shows a
    16×3 `warn` indicator until that window gets the focus.
  - Click: launch the app, focus its window, or move to the workspace that
    has its window. If the app is already focused, clicking cycles through
    its windows. In floating mode, clicking an app with one focused window
    minimizes it.
  - Middle-click opens a new window. Right-click opens a menu with "New
    window", "Pin to taskbar" or "Unpin from taskbar", "Move left" and
    "Move right" (pins only, where there is room), and "Close window".
  - Hover magnification (desktop only): hovering an app icon subtly scales
    it up to 1.20× and lifts it 3.5 px while raising immediate neighbours
    (~1.08×, 1.4 px) over 140 ms (`ease_out`), keeping the running indicator
    grounded and hit targets fixed. Start is exempt from the app wave and
    only scales subtly in place (1.08×, no lift) when hovered. Paused during
    pin reorder drags; zero wakeups once settled.
  - Taskbar popover opening shimmer: while a taskbar popover (Start, Quick
    Settings, Notification centre, Usage, Clipboard) rises and fades in with
    motion and glass enabled, a subtle diagonal glass refraction sheen
    sweeps upward across the card (`sin(π·t)` envelope), clearing completely
    once settled.
  - Reorder: drag a pinned app along the taskbar (past 8px it is a drag,
    not a click). The app follows the pointer within the pins, and the apps
    it passes slide aside; on release it settles into its slot and is saved
    to `taskbar_pins`. Hidden pins keep their places. "Move left" and "Move
    right" slide the same way. Running apps
    that are not pinned cannot be dragged. On phones the long-press menu
    moves pins instead.
- **Reading indicator** (right group, first): while the screen reader or
  the agent reads windows, a non-interactive cell shows the
  universal-access figure (screen reader) and an eye (agent), 14px in
  `accent`, with the accessible label "Screen reader is reading windows" /
  "Assistant is reading windows". It comes only from the compositor's
  `crystal_shell_v1.a11y_reading` event, stays on 5 s after the last read
  or action, and no app can draw or hide it
  (`accessibility_agent_spec.md`, I8). Absent otherwise.
- **Right:** the usage applet (microchip icon and CPU percent, memory icon
  and memory in use, `7%` / `5.7 GiB`) that opens the usage panel
  (`tray_widgets_design_spec.md`, "Usage panel"; not on phones). Then a
  status button (Do not disturb moon when on, Wi-Fi, a shield while a VPN
  is up, volume, battery icon, and percentage) that opens Quick Settings. Then the clock
  button: time over a short date (`12:57` / `Thu 19 Nov`), with an unread
  count badge on its left. The clock button opens the notification centre.

## Start menu

- Opens from the Start button, a Super tap, or Super+R. It is 600px wide,
  centered, and sits 8px above the taskbar. It has an 18px radius, glass,
  and 20px padding.
- **Search** field at the top (40px, 12px radius, `hover` fill). It has
  focus when the menu opens. Typing replaces the body with results in three
  groups: apps, settings actions ("Use tiling layout", "Change wallpaper",
  "Do not disturb", "Power saver"…), and files: recent ones, then up to six
  found in the home folder by name ("File · Documents", "Folder · …"), or by
  the words inside small text files ("Contains the words · …") when
  Privacy & Security turns on contents. The index
  (`~/.cache/crystal/search-index`) is rebuilt at idle priority only when
  Start opens and it is more than 30 minutes old; each search streams it on
  a worker thread, so the shell holds none of it. Arrow keys move the
  selection and Enter runs it. The body keeps the height of the idle
  layout and the results scroll inside it, so typing never resizes Start
  (a resize would reallocate the surface's buffers on every keystroke).
- **Launching:** an app runs its desktop entry's `Exec` line, quoted as
  GLib does: single quotes are accepted as well as the spec's double
  quotes, because real desktop files use them.
- **Pinned:** a 6-column grid of 44px tiles with labels.
- **Recent:** a 2-column list of recently opened files, each with a 32px
  type icon, the file name, and its folder.
- **Footer:** the user's avatar (their profile picture, else an `accent` disc
  with the initial in `on accent`) and name on the left, and a power button on
  the right
  (Lock, Sleep, Switch user, Log out, Restart, Shut down; Switch user only
  under Crystal's login manager). Log out ends the Crystal session and
  returns to the login screen. Switch user locks the session and shows the
  login screen on another VT; logging in as someone already logged in goes
  back to their session. Sleep, Restart, and Shut down
  act on the machine only in a real (DRM) session; a nested or headless
  session ends the Crystal session instead.
- Escape, a click outside, or the Start button closes it.

## Quick Settings

Replaces the separate tray popups. See `tray_widgets_design_spec.md`.

## Login screen

`crystal-greeter`, Crystal's display manager, shows it on the boot VT
(and on a free one to switch users) as `crystal-comp --kiosk`: one
full-screen surface, no shell. Over the default wallpaper: the clock (64px)
and the date, then a glass card (380px, 20px radius) with the people who
can log in (36px avatars with names when there are several, four to a
row, scrolling past two rows; Tab cycles), the chosen person's 72px
avatar and name ("Logged in" under someone with a session, gone when it
ends), a **Password** field (or whatever PAM asks next: a code, a new
password), **Someone else…** (a **User name** field for accounts not
listed; it is the first field when nobody is listed, and Escape returns to
the list), messages in `text 2` or `error`, the session to start when
more than one is installed (every one, four to a row), and **Log in**.
The keyboard button cycles only through the layouts configured, and the
network button shows Wired, Wi-Fi, Wi-Fi is off, or Offline (a slashed
Wi-Fi icon), following rfkill and link events. Bottom right: Sleep, Restart,
and Shut down; bottom left: **Back** while switching users. Secret fields end in an eye button that shows
or hides the text. Enter logs in, Escape clears. The screen never sees anyone's session; the root daemon
checks passwords through PAM and starts the session.

**First-run setup.** While no person's account exists (the distro
installer made none) and setup has not finished, the card is an
assistant instead (460px): Welcome (language, from `localectl`),
Keyboard, Wi-Fi (networks from `nmcli`, a password field for secured
ones, skippable), Time zone, Your account (full name, user name suggested
from it, password twice; every password field has the eye button, a picture from `/usr/share/pixmaps/faces`), and
Privacy (Location services and Weather, both off). Back and Next (or
Enter, Escape) move between steps; "N of 6" shows where. In the
language, keyboard, Wi-Fi and time zone lists, Up, Down, Page Up, Page
Down, Home and End move the selection, which stays in view. One Wi-Fi
scan or connection runs at a time, each with a deadline; a rescan keeps
the chosen network, and the Wi-Fi password reaches `nmcli` on its
standard input, never its arguments. Finish makes the
account an administrator through `crystal-admin add-user`, writes the
privacy choices and keyboard to its Crystal settings, and returns to the
login card with that person selected. The daemon applies setup requests
only while setup is still needed, so the login screen can never create
accounts later.

## Screen capture

Screen pixels leave the compositor only through `crystal-capture`. The
compositor offers `crystal_capture_v1` (one frame into a memory file, and
the windows on the current workspace) only on a connection it made itself
(I1): it starts `crystal-capture` from the root-owned install next to
`crystal-comp` (the check the accessibility consumers pass), with an
allowlisted environment (no `LD_PRELOAD`, `LD_LIBRARY_PATH`, or tool
hooks) and that connection on descriptor 3 (`CRYSTAL_CAPTURE_FD`). Each
grab, share, or recording gets a connection of its own by passing one end
of a socket pair over it (`connect`, at most 8 at once). No other process,
the shell included, can capture, and there is no third-party capture
protocol.

- **Starting it.** The compositor starts it for Print. Started any other
  way (D-Bus activation of the portal, `crystal-capture --record` from a
  menu or a terminal), `crystal-capture` gets no pixels: it asks the
  compositor through `crystal_capture_launcher_v1.launch` (offered to every
  client outside a security context) to start its own for that mode, and
  exits; for the portal it first waits until that one owns the bus name.
  At most 4 run at once, one portal, and one recording.

- It asks before every screenshot, recording, screen share, and colour
  pick, and never remembers the answer (no permission-store grant).
- **Print** (`Screenshot` shortcut): the prompt offers Screen, Window, or
  Region and a delay (now, 3 s, 5 s). The frozen frame opens in an editor
  window: click a window or drag a region, then draw with Pen or Box (red),
  Undo, and Copy (`image/png`) or Save (`~/Pictures/Screenshots`, under a
  name no other file has: a second shot in the same second gets "(2)";
  an existing file is never replaced).
- **Portal:** `crystal-capture --portal` is the D-Bus-activated backend
  for `Screenshot`, `PickColor`, and `ScreenCast`; it serves only the
  root-owned `xdg-desktop-portal` and shows the app id the frontend
  passes. `PickColor` returns only the colour the user clicked.
  `ScreenCast`, after its prompt, publishes the screen as a PipeWire
  `Video/Source` node (GStreamer `pipewiresink`) and hands its id to the
  portal; the share ends when the portal closes the session. Prompts run
  one at a time off the D-Bus loop, so closing a session, or a share
  ending, is handled while a prompt is open.
- **Recording** (`crystal-capture --record`): after the prompt, the same
  frames go to a GStreamer encoder (VP8/WebM, else H.264/MP4, whichever is
  installed) in `~/Videos`; a tray icon in the taskbar stops it. Stopping
  waits for the encoder to finish the file, and gives up on it only after 30
  seconds without progress.
- A share sends a frame only when the compositor draws one, at most 15 a
  second: its request carries the next-change flag, and the compositor
  holds it until a new frame, so a still screen wakes neither process.
  A recording takes 15 frames a second for its timing, with the
  changed-only flag. The compositor answers an unchanged request before
  reading anything back, so a still screen costs no read-back or copy.

## Input methods and the emoji picker

Composed input (CJK and other scripts) and the emoji picker come from one
program, `crystal-ime`. Apps speak `zwp_text_input_v3`; the compositor
offers `zwp_input_method_v2` and `zwp_virtual_keyboard_v1` only on the
connection it makes for `crystal-ime` (started from the root-owned
install, like the accessibility consumers, with an allowlisted
environment). Password and PIN fields never reach the input method: their
keys go straight to the app and their text is never shown to it.

- **Engines:** `crystal-ime` relays keys to Fcitx5 (its D-Bus frontend,
  client-side input panel) or IBus (its portal on the session bus), chosen
  by the `input_method` preference (`auto` takes whichever is installed,
  Fcitx5 first; `fcitx5`, `ibus`, `none`). Keys go only to an engine
  whose bus name is owned by its own binary (`fcitx5`, `ibus-portal`)
  installed root-owned, addressed by that owner's unique name; another
  owner gets nothing. The engine's composition shows
  inline in the app; its candidates show in a glass popup under the text
  cursor (above it near the bottom of the screen): the candidate with its
  label key, the selected one highlighted, page arrows, and the engine's
  auxiliary text above. Clicking a candidate picks it. Keys the engine
  does not use reach the app in typing order; one it does not answer
  within 300 ms goes to the app.
- **Emoji and symbols (`Super+.`):** a 376 × 420 glass popup at the text
  cursor: a search field (typing filters by name, every word a prefix),
  a tab per emoji group plus Recently used and Text Symbols (dashes,
  quotes, math, currency, arrows, Greek), and an 8-column grid. Arrows,
  Page Up/Down, Home/End move; Tab switches tabs; Enter or a click types
  the pick into the field and closes; Escape closes. The heading shows the
  selected character's name. The 32 most recent picks are kept in
  `$XDG_STATE_HOME/crystal/emoji-recent`. With no text field active it
  opens in the upper middle of the screen, says "Enter copies", and puts
  the pick on the clipboard.
- **Crystal's own apps:** every `crystal-ui` text field (`TextArea`,
  `TextField`) takes part on its own once focused: it reports its caret
  and text, shows composed text underlined at the caret, and takes
  committed text as typing. Entries an app keeps itself (Start search, an
  inline reply, Lattice's rename, the password prompt, Onyx) report
  themselves through `App::text_entry`. Onyx is a terminal: it cannot draw
  composed text, so the popup shows it above the candidates.
- **X11 apps:** with an engine, the session sets `XMODIFIERS`
  (`@im=fcitx`, `@im=ibus`), and once Xwayland runs `crystal-ime` points the
  engine's XIM server at its display (Fcitx5's `OpenX11Connection`, or
  `ibus-x11` for IBus); the engine draws its own candidates there. An X11
  app that starts Xwayland opens before the server is there and has no
  input method until it restarts.
- **Cost:** with no engine, `crystal-ime` starts on `Super+.` and exits when
  the picker closes; with one it stays, asleep in one poll. Keys go
  through it only while a text field (or a free picker) is active. Text
  measures through the font's fallback faces, so carets sit right after
  emoji and CJK; fallback faces load on first use.
- **Environment:** the session sets `GTK_IM_MODULE=wayland` and
  `QT_IM_MODULE=wayland` unless the user set them, so GTK and Qt use
  `zwp_text_input_v3`.

## Other apps' look

Crystal has no light or dark mode, so apps that only know those are told
the side the wallpaper put Crystal on (smoked glass is dark) and the
accent: live through `org.freedesktop.portal.Settings` (`color-scheme`,
`accent-color`, `contrast`), served by the shell, and at start-up through
GTK 3/4 `settings.ini` and a `crystal-colors.css` imported from
`gtk.css`, `kdeglobals`, and the X cursor theme (`~/.icons/default`).

The pointer and text sizes (Refract › Accessibility) go the same way: live
as `org.gnome.desktop.interface` (`cursor-theme`, `cursor-size`,
`text-scaling-factor`) on the portal, and at start-up in `settings.ini`
(`gtk-cursor-theme-size`, `gtk-xft-dpi`). Qt and X11 apps read no such
setting, so apps started from then on get `XCURSOR_SIZE` and `QT_FONT_DPI`
when the size is not the default. Crystal's own pointer follows the size at
once.

## Window management

### Two layouts, one switch

Every workspace uses the global **layout mode**:

- **Tiling** (Hyprland dwindle). Each new window splits the space of the
  previous one along its longer side. Gaps are 10px. Tiles fill the area
  between the top edge and the taskbar.
- **Floating** (Windows). Windows have their own position and size, overlap,
  and can be dragged, resized, snapped, maximized, and minimized.

You can switch modes from the taskbar layout button, the radio cards in
Quick Settings, Refract › Desktop & Windows, the desktop menu, Start search, or
Super+Shift+Space. Switching is instant and never moves a window:

- **Tiling → floating:** each window keeps its tiled rectangle as its
  floating geometry, so nothing jumps. You then drag from there.
- **Floating → tiling:** windows animate into the dwindle layout. Their
  floating geometry is remembered for the next switch.

A short on-screen pill ("Tiling" or "Floating windows") confirms the
switch for 1.1s.

In tiling mode, the window title bar menu floats or re-tiles one window.
Floating windows sit above the tiles. A tiled window that asks to be
maximized (`xdg_toplevel.set_maximized`) keeps its tile: it is never told
it is maximized there, and the request is remembered for floating mode. A
window whose minimum and maximum sizes are equal cannot be resized, so it
floats in both modes at that size.

### Dialogs

A window with a parent (`xdg_toplevel.set_parent`) is a dialog. It floats
in both modes at the size it picks (its first configure is 0×0), opens
centred over its parent inside the work area, and is raised with the
parent so it never falls behind it. A modal dialog (`xdg_dialog_v1`)
takes the focus whenever its parent would get it, from a click, the
taskbar, or a closing window. Closing a dialog focuses its parent again.
The parent still receives pointer events: apps filter them, as the
protocol asks. On a phone, dialogs open full-screen like other apps.

### Dragging a window with a drop (`xdg_toplevel_drag_v1`)

An app may attach a window to its drag-and-drop, as browsers do to tear
out a tab. The window then follows the pointer at the offset the app gave,
floating if it was tiled, and is never itself the drop target. It stays
where it was dropped. A window that opens during the drag opens under
the pointer.

### Window frame

Crystal draws this frame for apps that ask for it (`zxdg_decoration_manager_v1`
server-side mode; every Crystal app does). Apps that draw their own title
bar get no Crystal frame: those that ask for client-side mode (Chromium,
Electron) and those with no decoration object (GTK). Crystal crops them to
their window geometry, so their own shadows and resize margins are not
shown, adds the floating shadow below, and starts a move or resize when
they ask (`xdg_toplevel.move`/`resize`). Super+drag moves either kind.

- **Title bar:** 30px, transparent over the window glass, with a 1px
  `edge` line below. It shows a 16px app glyph at x=10 (or the pixel icon
  the window set with `xdg_toplevel_icon_v1`, box-filtered to 16px), then
  the title in 12.5px `body` (`text` when focused, `text 2` when not).
- **Controls (right):** three 40×30 zones for minimize, maximize, and close,
  drawn as 12px line glyphs. Hover fills a zone with `hover`. Close hover
  fills with `close hover` and turns the glyph white. In tiling mode, tiled
  windows show only close.
- **Frame:** a 1px `edge` ring. A focused floating window has the full
  shadow. A focused tiled window adds a 1.5px `accent` ring, so keyboard
  focus is visible without a glow.
- Double-clicking the title bar maximizes or restores a window (floating).
  Right-clicking it opens the window menu: float/tile, maximize,
  fullscreen, move to workspace, and close.
- **Resize** a floating window from any edge or corner, or with
  Super+right-drag. The border is invisible: it reaches 8px outside the
  frame and 5px inside a Crystal frame (none inside a client-drawn one),
  grabs both edges within 16px of a corner, and adds the 16px square
  inside the bottom-right corner. Windows stacked above cover it. Over it,
  the pointer turns into a double arrow along the edge or diagonal.
- Crystal chooses the size; the app only draws it. Each step is an
  `xdg_toplevel.configure` with the `resizing` state, one in flight at a
  time: the next size goes out when the app commits the last one. The
  edge opposite the one dragged stays put, placed from the size the app
  actually committed. Release sends a final configure without `resizing`.

### Snapping (floating)

Drag a window until the pointer touches the left or right edge to snap it
to that half, a screen corner to snap it to that quarter, or the top edge
to maximize. Hovering a floating window's maximize button for 400ms opens
the Windows 11-style frosted-glass **Snap Layouts** popover (50/50 halves,
60/40 split, 3-column thirds, and 2×2 quarters); hovering a zone previews it
and clicking snaps the window. A translucent accent preview shows the target
while you drag or hover. `Super+Shift+Arrows` snap halves/maximize/restore,
and `Super+Ctrl+1…4` snap quarters.

### Always on top, Picture-in-Picture, Show desktop, and Window rules

- **Always on top** (`Super+P` or window menu) stacks a window above normal
  tiled and floating windows, below panels, popups, and fullscreen windows.
- **Picture-in-Picture** (`Super+Shift+P`, window menu, or automatic for
  browser/video PiP windows) places a compact floating always-on-top window
  in the bottom-right corner and restores its previous frame when toggled off.
- **Show desktop** (`Super+D`, the right-edge taskbar strip, or a hot corner)
  minimizes all visible windows on the active workspace and restores them if
  toggled again.
- **Window rules** (`config.json` and Refract › Desktop & Windows) match
  `app_id` and/or `xdg_toplevel_tag_v1` to set initial workspace, floating,
  size, position, always-on-top, PiP, and content opacity.
- **Session restore** (`xdg_session_manager_v1`, or the older
  `xx_session_manager_v1`, plus fallback matching by `app_id` and tag)
  saves open windows on logout
  and restores their positions, sizes, workspaces, and flags on the next
  login.
- **Hot corners** trigger configurable actions (Overview, Start, Quick
  Settings, Notification centre, Show desktop, Lock screen) when the pointer
  enters a screen corner, re-arming once it leaves.

### Moving tiles

In tiling mode, dragging a tiled window's title bar (or Super+drag
anywhere on it) over another tile swaps the two. Super+Shift+arrows swap
with the neighbor in that direction. Super+J flips the first split.

### Workspaces

Workspaces 1–9, as in Hyprland. Each keeps its own windows and layout.
Switching slides the old workspace out and the new one in horizontally
over 240ms. With motion off, the switch is instant.

### Window switcher (Alt+Tab)

- Holding Alt and pressing Tab shows every window, on every workspace, as
  a centred row of thumbnails over the blurred wallpaper, most recently
  used first. Each card is up to 200px high, takes its width from the
  window (140–340px), and has the app glyph and name above it. The
  selected card and its label sit on an `accent`-tinted plate (16px radius,
  12px padding, 2px `accent` border). The selected window's title shows
  under the row at 15px.
- The first Tab selects the previous window, so a quick Alt+Tab flips
  between two windows. The row appears only after Alt+Tab is held for
  120ms, so the quick flip never flashes the screen, and settles in over
  120ms when motion is on (instant with motion off or Power saver on).
- Tab and Right move forward, Shift+Tab and Left move back, both wrapping.
  Releasing Alt (or Enter, or a click on a card) opens the selected window,
  switching to its workspace and restoring it if minimized. Esc keeps the
  window that was in front. Delete closes the selected window. Hovering a
  card selects it.
- A row longer than the screen shrinks to fit (down to 40%), then scrolls
  to keep the selected card on screen.

### Overview (Super+Tab)

Laid out like Windows Task View, as a full-screen layer over the blurred
wallpaper. When motion is on (and Power saver is off), cards glide from
their window frames into the grid and the desktop band slides up over
160ms; with motion off, it opens instantly.

- **Windows** of the active workspace fill the screen above the desktop
  band, in the column count that gives the biggest cards (at most 720px
  wide, 40px apart), each with its glyph and title above it. Hovering or
  the arrows select a card, which then sits on the same `accent`-tinted
  plate as in Alt+Tab.
- **Desktops** sit on a band along the bottom (`shade`, 1px `edge` top
  line). Each workspace up to the highest one in use is a card an eighth
  of the screen high (72–120px) showing the wallpaper and its windows'
  frames in miniature, labelled "Desktop N" above. The active one has an
  `accent` ring. A last **New desktop** card with a plus is the next empty
  workspace. Clicking a desktop shows its windows.
- **Search** appears only once you type: a 320×36px pill at the top with
  an `accent` border. Typing filters every window on every workspace by
  title and app name, read with the configured keyboard layout. Backspace
  edits, and Esc clears the search before it closes the overview.
- Clicking a window opens it. Dragging it onto a desktop card (including
  New desktop) moves it there; the card lights up with an `accent` tint
  and ring while it is a target. Middle-click or Delete closes a window.
  Enter opens the selected one. Esc, Super+Tab, a tap on Super, or a click
  on empty space closes the overview.

Both views hold the windows' pixels, so the compositor draws them, not the
shell. **Thumbnails are live but cost nothing idle:** SHM thumbnails are
cut once when the view opens and again only when their window commits a
new frame, at most ten times a second; GPU (dma-buf) windows are sampled directly from their imported
textures on the GPU (falling back to their glyph on a plain card on
software renderers). In both cases, only the updated card repaints, and
every thumbnail and buffer reference is freed when the view closes. Both
list up to 128 windows; only cards on screen hold a thumbnail, and the
Alt+Tab row scrolls to keep the selection on screen.

## Keyboard shortcuts

Super is the logo key. The Hyprland defaults are kept so muscle memory
transfers. The Windows-style keys for shell panels come in addition.

| Keys | Action | Source |
|---|---|---|
| Super (tap) | Start | Windows |
| Super+R | Start with search | Hyprland (`menu`) |
| Super+T | Open terminal (default: Onyx) | Crystal |
| Super+E | Open Lattice (files) | Hyprland |
| Super+B | Open default web browser | Crystal |
| Super+C | Close window | Hyprland (`killactive`) |
| Super+V | Clipboard history (paste, pin, delete, clear all); secrets a password manager marks (`x-kde-passwordManagerHint`) are never recorded and leave the clipboard with their app or after 45 s | Windows 11 |
| Super+J | Flip the split | Hyprland (`togglesplit`) |
| Super+F | Fullscreen | common Hyprland binding |
| Super+Arrows | Move focus | Hyprland (`movefocus`) |
| Super+Shift+Arrows | Swap window (tiling), snap (floating) | Hyprland / Windows |
| Super+1…9 | Go to workspace | Hyprland |
| Super+Shift+1…9 | Send window to workspace | Hyprland |
| Super+Scroll | Next or previous workspace | Hyprland |
| Super+drag | Move window, or swap tiles | Hyprland |
| Super+right-drag | Resize a floating window | Hyprland |
| Super+Shift+Space | Switch tiling ↔ floating | Crystal |
| Super+A | Quick Settings | Windows |
| Super+Shift+T | Focus the taskbar: Tab moves through its buttons, tray icons, and clock, Enter or Space activates, Esc gives the keyboard back | Windows (Win+T) |
| Super+N | Notification centre | Windows |
| Alt+Tab / Alt+Shift+Tab | Window switcher (desktop) | Windows |
| Super+Tab | Overview (desktop, also via taskbar button), app switcher (phone layout) | Windows (Task View) |
| Super+D | Show desktop (also via right-edge taskbar strip) | Windows |
| Super+P | Toggle always on top | Crystal |
| Super+Shift+P | Toggle Picture-in-Picture | Crystal |
| Super+= / Super+- | Magnifier: zoom in, zoom out | Windows |
| Super+Ctrl+Enter | Screen reader on or off | Windows (Narrator) |
| Super+Alt+key | Screen reader commands, only while it runs (`accessibility_agent_spec.md`, "Screen reader") | Orca / Narrator |
| Super+Ctrl+1…4 | Snap to top-left, top-right, bottom-left, bottom-right quarter | Crystal |
| Esc | Close the open panel | — |

Right Alt also acts as Super, for keyboards without a logo key, but by
default (`right_alt_super = auto`) only when no configured layout uses it as
AltGr: on UK, German, Polish and most other layouts it stays AltGr and
types its characters. Always and Never override that.

Apps add global shortcuts through the GlobalShortcuts portal only after the
user allows them: `BindShortcuts` opens the access prompt listing each key
and what the app says it does, and nothing is bound before **Allow**. A
trigger must hold Ctrl, Alt, or Super (the portal and the compositor both
refuse others), so no app can take plain or Shift-only typing.

Locking takes the keyboard and pointer from every window and releases what
they hold. Unlocking gives them back with the current modifiers. A key still
held from the lock screen reaches no window.

## Notifications

Notifications follow iOS. They are designed to cost nothing while they
wait.

### Banners

- A banner drops in at the top center, 10px from the edge. It is 380px
  wide, with a 20px radius and glass. It shows a 30px app glyph, the app
  name, `now`, a bold title, and up to two lines of body text.
- It stays for the banner time (default 5s; 3, 5, or 8s in Refract), then
  lifts away and moves into the notification centre. **One deadline timer**
  drives this. There is no countdown bar or other progress animation,
  because each would cost a redraw per frame.
- Hovering pauses the timer, and leaving restarts it. Hovering also shows
  the ✕ over the banner's top-left corner. Swiping it up (more than 24px),
  or clicking its ✕, dismisses it to the centre now. The banner does not
  follow the pointer during the swipe; the lift plays on release, because
  moving the surface under its own pointer events would jitter. Clicking
  the banner opens the app and removes the notification.
- Only one banner shows at a time. A new banner replaces the current one,
  and the replaced banner goes straight to the centre. A burst of
  notifications therefore costs one surface, not a stack.
- With Do not disturb on, no banner appears. The notification goes to the
  centre and the unread badge counts it.
- Enter: 280ms drop (24px) with fade. Exit: 220ms lift (30px) with fade.
  With motion off, both are instant. There is no scale: a fade and a move
  change only the surface's opacity and position and redraw nothing, while
  a scale would repaint the banner every frame.
- Opening the centre sends a showing banner into it at once.
- A new banner plays the alert sound chosen in Refract › Sound (Crystal,
  Chime, Pop, or None). With Do not disturb on, nothing plays.

### What a notification carries

- **Actions:** up to three buttons under the text, from the sender's
  actions (`ActionInvoked`, or the portal's `buttons`). The `default`
  action is a click on the card. After an action the notification goes,
  unless it is `resident`.
- **Inline reply:** an `inline-reply` action adds Reply. Reply opens the
  centre with a reply line on the card (the centre takes the keyboard);
  Enter or Send sends `NotificationReplied`, Escape cancels.
- **Picture:** `image-data` or a PNG `image-path` shows as a 44px thumbnail
  at the card's right, kept at most 128 pixels. Only the newest 8
  notifications keep their picture.
- **Progress:** the `value` hint draws a 4px accent bar under the body.
- **Urgency:** low goes to the centre with no banner or sound; critical
  shows through Do not disturb, has no banner deadline, and an error
  ring.
- **Transient** ones leave when their banner does.
- The sender hears what happened, addressed to it alone:
  `NotificationClosed` (dismissed, expired, or closed by a call),
  `ActionInvoked`, and `NotificationReplied`.
- **History:** the list (text only, not Crystal's own notices) is saved to
  `$XDG_STATE_HOME/crystal/notifications.json` on change and read back when
  the shell starts; restored ones have no actions.
- **Lock screen:** a count ("3 notifications"), the newest three as "App:
  Title", or nothing, as Refract › Notifications › On the lock screen says.

### Level OSD

The volume, microphone-mute, and brightness keys work everywhere. The
compositor takes them from every keyboard-like device (including the
separate "Consumer Control", "Video Bus", and vendor hotkey devices) and
hands them to the shell over `crystal_shell_v1.media_key`. Windows never
see them.

- Volume up and down step 5% (to the next multiple of 5, at most 100%).
  Raising the volume unmutes. Mute toggles the output mute; microphone
  mute toggles the default input. Brightness steps 5%, never below the
  minimum backlight. A held key repeats about 8 times a second.
- Each press shows the level OSD: a 260px glass pill, popover radius,
  centred just above the taskbar (below the status bar on phones). It
  holds the level glyph (muted speaker at 0% or muted, low speaker below
  34%, sun for brightness, microphone), an accent level bar, and the
  percentage, "Muted", or "Microphone on/off".
- It stays for 1.5s after the last press, on **one deadline timer**.
  Further presses update it in place and push the deadline back. Enter and
  exit use the banner's fade and an 8px rise; with motion off both are
  instant. The surface exists only while the OSD shows.
- With "Play feedback when volume changes" on, a short tick plays at the
  new level after each step.
- Levels that keys change are written to `config.json` once, when the OSD
  goes, so a held key does not rewrite the file on every step.
- Without an audio server or backlight the OSD says "No sound output",
  "No microphone", or "No adjustable backlight".

### Notification centre

- Opens from the clock button, Super+N, or (on phones) the left side of
  the status strip. It slides down from the top center: 420px wide (1.75×
  with text larger than 130% on the desktop, within the screen), a 26px
  radius, glass, and a light scrim behind it (the compositor's `scrim`
  token, 18% black, so no full-screen buffer exists). Opening it clears the
  unread badge.
- **Header:** the short date over a large clock (52px, light weight)
  (`Mon 28 Dec`, in the session language's own short form, e.g.
  `Mo., 28. Dez.` or `12月28日(月)`). Pressing the date opens Today (the
  date turns accent); pressing it again returns to the list. There are no
  tabs, no Do not disturb toggle (it is in Quick Settings), and no worded
  buttons.
- **Clearing:** under the clock, "Notification Centre" (heading, left)
  with one round ✕ button (32px, `surface`) on the right that clears
  everything. The ✕ buttons (32px here, 26px on groups) grow with the
  text size, up to double. Each group of two or more has its own round
  ✕ under its header or stack, like branches of a tree.
- **Now playing:** the current MPRIS player (track, player, previous,
  play/pause, next), also in Quick Settings and above the lock card.
  Players are followed through D-Bus signals only; playback keys go to it.
- **Today:** a month calendar (days with events in accent), the week's
  agenda from Evolution Data Server (GNOME Calendar, Evolution, and their
  CalDAV accounts; Evolution's local files when the service is missing),
  world clocks chosen in Refract › Date & Time, the weather (off until
  turned on there; Open-Meteo, at most every 30 minutes, when Today opens),
  a timer (1, 5, 10, 25 minutes; shows its end time, not a countdown), and
  a daily alarm. Timer and alarm ring as critical notifications.
- **List:** notifications grouped by app, newest first.
  - A group of one shows a single card.
  - A larger group collapses into a **stack**: the newest card with one or
    two thinner cards peeking out underneath, and below, right-aligned,
    "N more from App" right beside the group's ✕. Clicking the stack expands the group into a
    header (a ⌃ collapse button and the group's ✕) followed by every card.
  - Cards show ✕ on hover. Clicking a card opens the app.
- **Empty state:** a bell icon and "No notifications".

Every empty state uses this one look (`empty_state` in `crystal-ui`): a 26px
`text 3` icon over a centred `text 2` line, 28px above and below, with an
optional 12px caption hint. The clipboard panel shows "Nothing here" with its
hint, and an empty Lattice folder shows a folder (or Trash) icon and "This
folder is empty" ("Trash is empty"), centred in the file view.

### Crash reports

- When an app quits unexpectedly (it dumps core), a Crystal notification
  says "*App* quit unexpectedly. Click to open it again." Clicking reopens
  the app. A repeat crash replaces that app's notification instead of
  adding another.
- Only processes that owned a window, or Crystal's own programs, are
  reported. Helpers without a window (browser renderers, command-line
  tools) stay quiet.
- For Crystal's own processes (`crystal-*`), the shell also saves the
  `coredumpctl info` output (metadata and stack trace) to
  `$XDG_STATE_HOME/crystal/crashes/`, and the body adds "A crash report was
  saved." The newest 20 reports are kept. A crashed process that is not an
  app (the compositor, the shell) shows "Crystal Desktop quit unexpectedly"
  or "The taskbar quit unexpectedly", and clicking opens the reports folder
  in Lattice.
- The source is systemd-coredump's store. The shell watches it with
  inotify, so only a new dump wakes it. The newest crash handled is
  remembered in the reports folder, so a shell started later in the same
  boot reports the compositor's or the previous shell's crash.
- A report is collected 2s after the crash, once systemd-coredump has
  written the journal entry, and retried at 5, 15, and 60s if it is not
  there yet. That deadline is the only timer, and it exists only while a
  report is due. Without systemd-coredump nothing is reported and nothing
  wakes.

### Why this is cheap

- The centre is drawn only while it is open. When closed, a notification
  is just text in a list: app id, title, body, and timestamp.
- Apps turned off in Refract (`muted_apps`) are dropped on the D-Bus
  thread, so they never wake the shell.
- History is bounded at 50 notifications. The oldest are dropped. No
  images are kept, and the app glyphs come from the shared icon cache.
- Relative times ("5 min ago") are computed when the centre opens. They do
  not tick while it is open.
- Grouped stacks draw one full card per group.
- D-Bus `Notify` calls coalesce. A burst wakes the shell once.

## Phone layout

Phone mode applies when the logical width is below 640px. It follows iOS.

### Rules

- **No workspaces.** The workspace switcher and the layout button are
  hidden, Super+1…9 does nothing, and every open window belongs to one
  flat list. The desktop's workspace assignments are kept and come back
  when the screen grows.
- **One app at a time, full screen.** The focused app fills the area
  between the status strip and the home bar, with no title bar and no
  radius (the panel's own corners frame it). Tiling and floating do not
  apply.
- **No floating windows.** Floating is off on phones, along with every way
  to reach it: the layout cards in Quick Settings and Refract, the desktop
  menu item, the Start search actions, and Super+Shift+Space.
  Refract › Desktop & Windows reads "Window layout: Full screen". The
  user's desktop choice of tiling or floating is kept and comes back when
  the screen is desktop-sized again.
- **Status strip:** 36px at the top, glass. The time (with the unread
  count) is on the left and opens the notification centre. Do not disturb,
  Wi-Fi, and battery are on the right and open Quick Settings, as on iOS.
- Banners, the notification centre, Start, and Quick Settings span the
  width minus 8px on each side.

### Home screen and dock

- When no app is in front, the **home screen** shows the wallpaper,
  Lattice desktop icons, and the **dock**: the taskbar at 56px high with a
  22px radius, holding Start and the app glyphs. Tapping an app glyph opens
  it, or brings back its existing window.
- While an app is in front, the dock slides away (220ms) and the
  **home bar** takes its place: a 134×5 pill centered in a 24px strip at
  the bottom edge, in `text` at 70% opacity.

### Home bar gestures

| Gesture on the home bar | Result |
|---|---|
| Short swipe up (24–140px) | Go home. The app stays open. |
| Long swipe up (more than 140px), or a tap | Open the app switcher |
| Swipe sideways (more than 60px) | Previous or next open app |
| Super+Tab | Open or close the app switcher |

While you swipe up, the app shrinks and rises with your finger. That gives
direct feedback without an animation running on its own.

### App switcher

- A full-screen layer over a blurred backdrop. Open apps appear as cards in
  a horizontal row that snaps to center, most recently used first. Each
  card is 66% of the screen width, has a 22px radius and a shadow, and
  carries the app glyph and name above it.
- **Tap a card** to open that app. **Swipe a card up** to close the app.
  The card flies up and the row closes the gap. Tapping empty space goes
  home. Escape returns to the current app.
- From the keyboard: arrows move between cards, Enter opens, Delete closes.
- When the last card closes, the switcher goes home.
- **Cards are snapshots.** Each shows the app's last presented frame,
  scaled once when it comes within two cards of the selection. Cards
  further away hold no snapshot, so up to 64 apps stay reachable with five
  snapshots at most. Nothing in the switcher redraws live, and every
  snapshot is freed when it closes.
- Closing an app from inside the app (not from the switcher) returns home,
  as on iOS.

## Context menus

One menu model drives every context menu. A menu has a header (title,
subtitle, icon), an optional **quick-action strip**, and items. An item has
a label, an icon, a shortcut hint, and optionally a check mark, a submenu,
a disabled state, or the destructive style. The desktop and the phone draw
the same model in two ways.

### Desktop: right-click menu (Windows 11 style)

- Glass, a 14px radius, 6px padding, 220–320px wide, kept 8px inside the
  screen.
- **Quick-action strip** on file menus: four 44×34 icon buttons along the
  top (Cut, Copy, Rename, Delete), then a divider. Their tooltips carry the
  shortcut ("Cut (Ctrl+X)").
- **One control per action.** An action in the strip never repeats as a
  row, on the desktop or the phone. Dividers left empty by this collapse.
- **Rows:** 32px high, 10px horizontal padding, a 16px icon (or a check
  mark for the chosen option), the label, and a right-aligned shortcut hint
  in `text 3`. Destructive rows use `error`. Disabled rows are at 40%.
- **Submenus** (New, View, Sort by, Open with) show a chevron. Hovering
  the row opens a flyout to its right, or to its left if there is no room.
- Escape, a click outside, or choosing an item closes the menu.

### Phone: long-press action sheet (iOS style)

- **Long-press** (480ms without moving more than 8px) on anything that has
  a menu opens it. The tap that follows is swallowed.
- The **action sheet** rises from the bottom (260ms) over a 30% black scrim,
  8px from the edges:
  - a header with the item's 36px glyph, name, and kind;
  - the quick-action strip as four 60px buttons (icon over label);
  - grouped rows: 50px high, label on the left at 16px, icon on the right,
    groups separated by a 6px band. As on the desktop, actions in the strip
    are not repeated as rows;
  - a separate **Cancel** button below (54px, accent, semibold).
- Choosing a row with a submenu slides its items in, with a back row at the
  top named after the parent.
- Tapping the scrim or Cancel closes the sheet.

Both forms use Up/Down or Tab/Shift+Tab to move through enabled controls.
Home and End select the first and last control. Enter or Space activates it.
Right opens a submenu, Left or Backspace returns, and Escape dismisses.

### Menus

| Where | Items |
|---|---|
| File or folder | strip: Cut, Copy, Rename, Delete · rows: Open · Open in new window (folders) · Open in new tab (folders in Lattice) · Open with ▸ · Compress to ZIP · Copy path · Add to Places (folders) · Pin to taskbar / Unpin from taskbar (programs) · Properties |
| Item in Trash | Restore · Delete forever · Properties |
| Empty space in a folder | View ▸ (Grid, List, Show hidden files) · Sort by ▸ (Name, Date modified) · New ▸ (Folder, Text file) · Paste · Empty Trash (Trash only) · Open terminal here · Properties |
| Places sidebar entry | Open · Open in new window · Remove from Places · Empty Trash (Trash) · Properties |
| Empty desktop | View ▸ (Large, Medium, Small icons, Show desktop icons, Snap to grid, Show hidden files) · Sort by ▸ · New ▸ (Folder, Text file) · Paste · Open terminal · Open files · Switch to tiling/floating (desktop only) · Change wallpaper · Display settings · Personalize |
| Desktop Trash | Open · Open in new window · Empty Trash · Properties |
| Window title bar | Float/Tile · Maximize · Fullscreen · Move to workspace N · Close |
| Taskbar app | New window · Pin to taskbar / Unpin from taskbar · Close window(s) |

Lattice supplies these desktop actions on its desktop layer. If that
process is unavailable, the shell menu leaves file actions disabled.
Change wallpaper opens Refract › Wallpaper and Personalize opens Refract ›
Appearance.

Paste shows the clipboard item's name ("Paste “notes.txt”") and is
disabled when the clipboard is empty. A cut item is drawn at 50% opacity
until it is pasted.

### Properties

A 340px glass card (full width on phones) with the item's glyph, name, and
kind, then rows for Type, Location, Size or Contains, and Modified, plus
the original location for items in Trash, a persistent **Show hidden files**
switch (synced with `View ▸ Show hidden files` and `Ctrl+H` in
`config.json`), and a Close button. Escape or a
click outside closes it.

## Wallpapers

The wallpaper sets the whole look, so the set covers both sides.

| Wallpaper | Kind | Brightness | Look |
|---|---|---|---|
| Aurora (default) | gradient | 0.84 | bright side |
| Midnight | gradient | 0.12 | dim side |
| Dusk | gradient | 0.86 | bright side |
| Ember | gradient | 0.10 | dim side |
| Snow | gradient | 0.90 | bright side |
| Nebula | image (`wallpaper.png`) | 0.06 | dim side |

- Gradient wallpapers are rendered once at the output's resolution into
  the wallpaper buffer and need no image file in memory. Images are decoded
  once and scaled to the output.
- User images work the same way: PNG, JPEG or BMP, shrunk while they
  decode to the smallest whole-factor size that still covers the output
  (at most 16 MP kept), so a 5K or 8K picture works. Their brightness is
  measured from the glass cache like any other wallpaper. One that cannot
  be shown leaves Aurora and a notification saying why.
- Glass looks best over color, so the gradient wallpapers keep soft
  saturated areas where the taskbar and popovers sit.

## Motion

| Element | Motion | Duration |
|---|---|---|
| Popovers (Start, Quick Settings, centre) | fade with an 8–10px rise or drop | 160ms |
| Banner in / out | drop / lift with fade | 280 / 220ms |
| Level OSD in / out | fade with an 8px rise | 280 / 220ms |
| Window open / close | fade from 96% scale | 160ms |
| Tiling relayout | rectangles glide to their new place | 200ms |
| Taskbar reorder | apps slide to their new slots | 200ms |
| Workspace switch | horizontal slide | 240ms |
| Phone dock hide / show | slide | 220ms |
| Action sheet | rise and fade in the scrim | 260ms (scrim 220ms) |
| Action sheet subpage and PushStack | horizontal slide | 220ms |
| Drawer | slide from left and fade in the scrim | 220ms |
| Switcher card close | fly up | 200ms |
| Hover | instant | — |

All motion uses one ease-out curve, `cubic-bezier(0.2, 0.8, 0.2, 1)`. The
`animations` config, `--no-animations`, reduced motion, and power saver
disable all of it. Animations run only while something changes. Nothing
loops or idles.

## Sessions and backends

One compositor core drives every output and never branches on the backend
(`crystal_comp::desktop::Backend`). Nested and DRM outputs look identical at
equal virtual sizes.

| Backend | Use |
|---|---|
| `drm` | The real session, on DRM/KMS and evdev from a VT. `auto` picks it without `WAYLAND_DISPLAY`. |
| `nested` | A development window in a host Wayland compositor (Hyprland). `auto` picks it with `WAYLAND_DISPLAY`. |
| `headless` | The deterministic software renderer behind the unit tests and goldens. |
| `offscreen` | The whole session in Vulkan into an image that is never shown, to test the GPU path and client dma-bufs without a VT. No display pacing. |

The compositor starts its siblings (`crystal-shell`, the apps) from its own
directory and gives them its inner display, never the host's, so children
cannot reach the outer compositor by mistake. The shell is a supervised
process: when it exits unexpectedly it restarts with bounded exponential
back-off, and the session and its apps carry on. Its private
`crystal_shell_v1` global is offered only over an inherited socket pair,
never on the public inner socket.

### Direct session (DRM/KMS)

- The user needs `/dev/dri/card*` (logind's seat ACL, or the `video`
  group) and input devices. Under crystal-greeter the session's root worker
  opens `/dev/input/event*` for the compositor while the session is on
  screen and revokes them on a VT switch (`linux_distro.md`); under another
  display manager `71-crystal-input.rules` puts them in the seat ACL, or
  the user is in `input`. No seatd or logind API.
- Crystal prefers the built-in panel (eDP, LVDS, or DSI) and drives its
  preferred mode. Page flips are event driven.
- The display powers down after `--idle-blank SECONDS` (default 300, `0`
  disables, Refract › Displays › Turn off screen).
- Input comes from libinput, loaded at run time. Without it, Crystal reads
  evdev itself, with hotplug through inotify on `/dev/input`. Either way,
  touchpads get gentle acceleration, two-finger scrolling, tap-to-click
  (one finger left, two right, three middle), clickfinger buttons on
  clickpads, and disable-while-typing.
- With libinput, apps also get touchpad swipe, pinch, and hold gestures
  (`zwp_pointer_gestures_v1`, sent to the window under the pointer when the
  gesture starts), touchscreens (`wl_touch`), and drawing tablet tools
  (`zwp_tablet_manager_v2`: pressure, tilt, distance, rotation, slider,
  wheel, and barrel buttons; pads are not offered).
- A touch or pen on anything that does not take it (Crystal's title bars
  and shell, the lock screen, apps without `wl_touch` or a tablet seat, an
  open menu or switcher) is the pointer. The first finger or the pen tip
  is the left button, and the pen's barrel buttons are right and middle. A
  pen over an app that takes it still moves the cursor.
- Clients get a full XKB keymap compiled by runtime-loaded
  `libxkbcommon.so.0` (`crystal_sys::xkb`): international layouts,
  variants, dead keys, Compose, AltGr, and per-window layout switching
  (`Super+Space`). Nested sessions pass the host keymap through unchanged.
- `Ctrl+Alt+F1..F12` switches VTs. A switch releases DRM master and input
  and sends key releases, so no key sticks. Exiting, `SIGTERM`, `SIGINT`,
  or `SIGHUP` restores the console's CRTC, gamma table, text mode, and
  keyboard mode.

### Nested development session

- The last non-fixed window size is kept in
  `$XDG_STATE_HOME/crystal/nested-size`. Each session has its own
  `$XDG_RUNTIME_DIR/crystal-wayland-$PID` socket.
- When the host offers `zwp_keyboard_shortcuts_inhibit_manager_v1`,
  `Ctrl+Alt+G` toggles shortcut capture; losing focus releases it. Right
  Alt follows `right_alt_super` as on a VT.
- `F11` toggles fullscreen. `F12` (`--debug-overlay`) shows FPS, frame
  time, damage, surface, focus, workspace, buffer age, and protocol-error
  counts. Only the nested window keeps these two keys; on every other
  backend they go to apps (browser fullscreen and developer tools, Opal's
  fullscreen).
- `--trace-wayland=outer|inner|all` logs direction, client, object,
  interface, opcode, byte count, and descriptor count, never payloads:
  no clipboard data, client pixels, or notification text. `--capture`
  writes Crystal's own output, not the host desktop.

### Colour, Night Light, and HDR

Refract › Displays sets these, and the compositor applies them live.

- **Night light** warms the white point from 5500 K (warmth 0) to 2000 K
  (warmth 100). Sunset and sunrise come from the time zone's coordinates in
  `/usr/share/zoneinfo/zone1970.tab`, with no location service. It is
  programmed into the CRTC gamma table, so it costs nothing per frame, and
  the compositor sleeps until the next schedule change.
- **Colour profile** loads an ICC v2/v4 display profile from
  `~/.local/share/icc`, `/usr/share/color/icc`, or `/var/lib/colord/icc`.
  Its `vcgt` calibration goes into the gamma table under Night Light, and
  its primaries describe the display to colour-managed clients. SDR content
  is not gamut-mapped through it.
- **HDR** (Vulkan renderer, a display whose EDID accepts SMPTE ST 2084)
  switches the connector to BT.2100 PQ at 10 bits per channel
  (`HDR_OUTPUT_METADATA`, `Colorspace`, `max bpc`). Frames compose into a
  half-float buffer, so SDR content blends exactly as on an SDR display;
  damage is then encoded as PQ with SDR white at the chosen luminance
  (203 cd/m² by default). Direct scan-out is off in HDR. Another VT gets an
  SDR signal and the console's gamma back.
- `wp_color_management_v1` describes the output (sRGB, or PQ/BT.2020 with
  the display's gamut and luminance) and accepts parametric surface
  descriptions: sRGB, gamma 2.2, BT.1886, linear, and PQ transfer with
  sRGB, BT.2020, or Display P3 primaries. The GPU renderer converts them
  into the composition space and tone-maps HDR highlights into the output's
  headroom. Client dma-bufs may be 10-bit (`AR30`, `XR30`, `AB30`, `XB30`).
  The software renderer offers only sRGB and gamma 2.2. ICC surface
  descriptions are not offered.

### Magnifier and colour filter

Refract › Accessibility sets both, and the compositor applies them live.

- **Full screen** zooms the whole screen around the pointer: the point under
  it stays in place, and the view reaches each screen edge as the pointer
  does. **Lens** enlarges a 480×300 rectangle (at most half the screen)
  centred on the pointer, framed in 2px of `accent`. Input needs no mapping,
  and neither animates. Both work on the lock screen.
- Windows are composed at their own size into one extra buffer; a last pass
  copies the changed part to the screen, enlarged and filtered. Moving the
  view runs only that pass. While both are off, the buffer and the pass do
  not exist. Direct scan-out is off while they run.
- **Colour filters** are a matrix on sRGB values, then an inversion for the
  inverted ones. The corrections shift what the eye misses (Machado et al.
  2009) into channels it sees. Where the display can (a CRTC with a gamma
  table and colour matrix, in SDR), it filters by itself: matrix in `CTM`,
  inversion in the gamma table, at no cost per frame and with direct
  scan-out still on. Otherwise (HDR, nested sessions, or a driver that
  refuses) the last pass filters.
- The cursor plane's image is enlarged and filtered with the rest. A pointer
  too large for the plane is drawn into frames until it fits again.
- Captures, recordings, and screen shares show the desktop without either.

### Fullscreen games and video

Only the DRM backend does any of this.

- **Direct scan-out.** An opaque XRGB8888 dma-buf that fills the screen (a
  window's, or a subsurface's) is flipped onto the display with no
  composition, while nothing is drawn over it, its content is sRGB, it is
  neither y-inverted nor turned (`set_buffer_transform`), and the pointer
  is on the cursor plane. The flip waits for the client's
  implicit or explicit fence. A fullscreen window's dma-buf feedback first
  lists the layouts the display scans out, so clients allocate those.
- **Tearing.** A fullscreen window that sets `wp_tearing_control_v1` to
  `async` is flipped without waiting for vblank, composed or not, while
  nothing is drawn over it. Where the hardware refuses, the flip waits.
  Content of type `video` never tears.
- **Refresh rate.** `wp_content_type_v1` picks it: the highest for a `game`;
  for a `video`, the lowest multiple (two or more) of its frame rate, so
  that every frame lasts equally long; the display's preferred rate
  otherwise. The frame rate is measured over 48 committed frames, without a
  timer. Only a change the display makes without blanking is made, and
  `wl_output.mode` tells clients. `photo` changes nothing.
- The hints are the topmost window's, or those of its subsurface. They are
  ignored unless it is fullscreen, and in Power saver.

### Wayland protocols

Clients draw into `wl_shm` buffers or, with Vulkan, `zwp_linux_dmabuf_v1`
buffers. Positioners are validated, and frame callbacks fire only after
Crystal presents. An app that stops
reading for a while keeps its connection: up to 1 MiB of events waits for
it, with pointer motion reduced to the latest position. Only an app that
falls further behind is disconnected. A protocol error is sent as
`wl_display.error` before the connection closes: on the object, with the
code from its interface's error enum, or on `wl_display` as
`invalid_method`, naming the object, when no code fits. An error a
protocol assigns to a related interface is raised on that object:
`xdg_toplevel_session_v1.rename` name errors on its `xdg_session_v1`, and
a toplevel-drag source used as a selection as `invalid_source` on its
`xdg_toplevel_drag_manager_v1`. Binding a global that does not exist at
that version is `wl_display.invalid_object`. `invalid_method` covers what
no protocol gives a code for: an unknown opcode or a request above the
bound version, an argument of the wrong interface or a missing file
descriptor (as libwayland reports both), Crystal's own limits (MIME types,
icon buffers, text lengths, descriptor-holding objects), and checks on
interfaces whose XML has no error enum, or none for that case (the
Crystal protocols except `crystal_a11y_v1`, `zwp_input_method_v2`, pointer
constraint regions and lifetimes, content types, and tearing hints).
`wl_surface` refuses requests newer than the bound version.

Some checks are lenient on purpose, because real clients break under the
strict rule: `ack_configure` serials are not matched, a buffer may be
attached before the first configure, destroying an object with live
children does not raise `defunct_*`, popups are configured at `get_popup`,
toplevel icons accept ARGB, syncobj buffers may be committed without
points, a failed acquire-fence export is ignored, and the dma-buf `create`
path is accepted alongside `create_immed`. Other interfaces accept
requests above the bound version.

**Surfaces and windows**

| Protocol | Version | Notes |
|---|---|---|
| `wl_compositor`, `wl_subcompositor` | 7, 1 | Synchronized subsurfaces keep their state until the parent commits. All eight `set_buffer_transform` values are honoured: SHM buffers are read turned on commit, and dma-bufs are sampled turned by the GPU renderer (never scanned out directly). Buffer release events (`get_release`) say when a buffer is free. An SHM or single-pixel buffer is copied on commit; its `wl_buffer.release` is sent just before the frame callback that commit asked for (at once without one, and when the client commits another buffer), so a frame-paced client wakes once a frame. |
| `wl_shm`, `wl_output`, `wl_fixes` | 3, 4, 2 | |
| `wp_viewporter`, `wp_fractional_scale_manager_v1`, `wp_single_pixel_buffer_manager_v1` | 1 | |
| `xdg_wm_base` | 7 | Suspended and constrained states, the window manager's capabilities, `show_window_menu`, and popup grabs, which a click outside or a focus change ends. |
| `zxdg_decoration_manager_v1` | 2 | See [Window frame](#window-frame). |
| `xdg_wm_dialog_v1` | 1 | See [Dialogs](#dialogs). |
| `xdg_toplevel_drag_manager_v1` | 1 | See [Dragging a window with a drop](#dragging-a-window-with-a-drop-xdg_toplevel_drag_v1). |
| `xdg_toplevel_icon_manager_v1` | 1 | The best-fitting SHM icon is read once and kept at 48px, plus a 16px title-bar copy. |
| `xdg_toplevel_tag_manager_v1` | 1 | Tags up to 256 bytes, for window rules. |
| `xdg_activation_v1` | 1 | Random tokens. A window without a token from the user's input asks for attention instead of taking the focus. |
| `zxdg_exporter_v1`, `zxdg_exporter_v2`, `zxdg_importer_v1`, `zxdg_importer_v2` | 1 | One app's toplevel can parent another's. Handles are unguessable, at most 32 per app. |
| `xdg_session_manager_v1`, `xx_session_manager_v1` | 1 | Random session ids, one holder each. |
| `zxdg_output_manager_v1` | 3 | The output's logical position and size. |
| `wp_alpha_modifier_v1` | 1 | Fades the content only, never Crystal's frame. A faded surface is never scanned out directly. |
| `xdg_system_bell_v1` | 1 | One `system_bell` per shell update plays the alert sound unless Do not disturb is on. With **Flash the screen for alerts** on, the compositor also tints the screen with `accent` for 150 ms, at most twice a second (also not in Do not disturb). It does not fade, so it works with animations off. |

**Timing and buffers**

| Protocol | Version | Notes |
|---|---|---|
| `wp_presentation` | 3 | When each update reached the screen: the page flip's kernel vblank time and sequence, with the vsync, hardware-clock, and hardware-completion flags. Nested and headless sessions sample the clock at submission and set no flags. |
| `wp_fifo_manager_v1`, `wp_commit_timing_manager_v1` | 1 | Updates wait, at most four deep, for the frame or the time they name. A queue moves only when Crystal draws a frame, and a commit-timing deadline is a real timer, so nothing polls. A hidden surface's queue waits for a real frame. |
| `zwp_linux_dmabuf_v1` | 6 | Vulkan only. Single-plane buffers. A y-inverted buffer is drawn flipped and never scanned out directly. An interlaced buffer (both fields interleaved line by line) is shown as one progressive frame (weave); bottom-first only orders the fields in time, so it changes nothing on screen. A flag the protocol does not define fails the buffer, and from `create_immed` it is a failed buffer that shows nothing, not an error. See [Rendering](#rendering). |
| `wp_linux_drm_syncobj_manager_v1` | 1 | Explicit sync, where the driver supports it. |
| `wp_content_type_manager_v1`, `wp_tearing_control_manager_v1` | 1 | See [Fullscreen games and video](#fullscreen-games-and-video). |

**Input**

| Protocol | Version | Notes |
|---|---|---|
| `wl_seat` | 11 | Pointer (the app's own cursor images, scroll sources and wheel clicks, warps), keyboard (a full XKB keymap), and touch while a touchscreen is attached. |
| `wp_cursor_shape_manager_v1` | 2 | A tablet tool's shape shows while the pen is over its window. |
| `zwp_pointer_gestures_v1` | 3 | Swipe, pinch, and hold. |
| `zwp_tablet_manager_v2` | 2 | Tablets and tools. No pads. |
| `zwp_relative_pointer_manager_v1`, `zwp_pointer_constraints_v1` | 1 | Locks and confinement within a region. When a lock ends, its cursor position hint places the pointer. |
| `wp_pointer_warp_v1` | 1 | Only within the surface under the pointer, with the latest enter serial, and never while the pointer is locked. |
| `zwp_input_timestamps_manager_v1` | 1 | |
| `zwp_keyboard_shortcuts_inhibit_manager_v1`, `zwp_idle_inhibit_manager_v1` | 1 | |
| `zwp_text_input_manager_v3` | 2 | See [Input methods and the emoji picker](#input-methods-and-the-emoji-picker). |
| `wl_data_device_manager`, `zwp_primary_selection_device_manager_v1` | 4, 1 | The clipboard and drag-and-drop. Transfer descriptors go straight to the source over `SCM_RIGHTS`, so Crystal never reads clipboard data. Drags need the serial of a button press, touch, or pen tip still held, and the finger or pen then moves the drag. A drag asked for while another runs is cancelled. The drop target is the surface under the pointer, never the drag icon (an icon committed before the drag is an overlay from its start). While Ctrl is held, a drag settles on copy wherever both sides allow it, since the target has no keyboard focus to see Ctrl. |

**Colour and effects**

| Protocol | Version | Notes |
|---|---|---|
| `wp_color_manager_v1` | 3 | See [Colour, Night Light, and HDR](#colour-night-light-and-hdr). |
| `wp_color_representation_manager_v1` | 1 | Premultiplied RGB only. |
| `ext_background_effect_manager_v1` | 1 | An app's blur region becomes frosted glass behind it, like Crystal's own: up to 64 rectangles, more become their bounding box. |

**Sandboxes and Crystal's own**

- `wp_security_context_manager_v1` is offered to every app except those
  already inside a sandbox (Flatpak attaches their connections through
  it). The listening sockets share the public socket's accept loop, one
  poll set: at most 30 are open at once, and 4 per connection.
- `crystal_theme_v1`, `crystal_glass_v1`, and `crystal_a11y_provider_v1`
  go to every app. `crystal_shell_v1` goes only to the shell, over an
  inherited socket. `crystal_capture_v1` goes only to the root-owned
  `crystal-capture`, `zwp_input_method_manager_v2` and
  `zwp_virtual_keyboard_manager_v1` only to `crystal-ime`, and
  `crystal_a11y_consumer_v1` only to the accessibility consumers.

**Not offered**

- `ext_session_lock_v1`, `ext_idle_notify_v1`,
  `ext_foreign_toplevel_list_v1`, and `ext_data_control_v1`: the lock
  screen, idle handling, and window switcher are Crystal's own.
- `zwp_xwayland_keyboard_grab_manager_v1`: it would let any X11 app take
  every key, Crystal's shortcuts included.
- `wp_drm_lease_device_v1` (VR headsets) waits for non-desktop outputs.
- Screen pixels go out only through `crystal-capture` (see
  [Screen capture](#screen-capture)).

On Linux, X11 apps run through `xwayland-satellite`, which Crystal starts
when the first X11 client connects to the display it holds (`DISPLAY`,
Refract › Desktop & Windows › X11 apps). Their windows arrive as ordinary
`xdg_toplevel`s and popups and get Crystal's frame.

## Efficiency budget

These are design targets. `crystal-acceptance` checks idle wakeups and
memory over ten seconds with every app open, and damage during a drag.

### CPU and wakeups

| State | Target |
|---|---|
| Idle, nothing changing | 0 wakeups/s in compositor and shell |
| Clock | 1 wakeup per minute, on the minute |
| Banner showing | 1 deadline timer, no per-frame work |
| Level OSD showing | 1 deadline timer, redraws only on a key press |
| Notification centre open | redraws only on change |
| Pointer moving over the desktop | cursor damage only |
| Window drag at 60 Hz, 1080p | damage limited to the old and new window rectangles |
| A client drawing one frame per frame callback | the client wakes once a frame for the compositor (its SHM buffer's `wl_buffer.release` goes out with the callback) |
| Power saver | blur off, motion off, frame rate capped at 30 Hz |

### Rendering

The compositor core describes each frame as painter calls and never knows
which renderer runs them (`crystal-comp/src/paint.rs`).

- **Vulkan (default on DRM).** The frame is composed by the GPU straight into
  one of two tiled scan-out images (Intel framebuffer compression needs a
  tiled layout), repainting only this frame's damage plus whatever that
  image missed while the other one was shown (buffer age). Client SHM
  surfaces live in one texture each and upload only their damaged rows.
  Live blur runs on the GPU at ¼ resolution. Title bars, icons, and text
  are drawn by the software renderer into small cached textures.
  The CPU records a frame in under 1 ms.
- **Software (fallback and golden reference).** The same calls run on the
  software canvas. Goldens are always rendered this way, so they stay
  deterministic. A Vulkan error at runtime switches the session to
  software and redraws everything. Refract › Displays › Rendering ›
  Software forces it for the next session; `--renderer` (or the file
  `~/.local/state/crystal/renderer`) overrides that choice.
- **Energy rules hold for both.** No frame while blanked, on an inactive VT,
  or before the previous one has completed: the GPU frame's completion
  fence is polled with the other descriptors, never waited on. An idle
  desktop submits nothing.
- **Pointer.** The DRM cursor plane shows the pointer, so motion alone
  redraws nothing (with the magnifier on, only its last pass).
- **Client GPU buffers.** With Vulkan, `zwp_linux_dmabuf_v1` (version 6
  feedback, single-plane buffers) is offered. Client dma-bufs are imported once per buffer and
  sampled in place. The compositor's GPU waits on the client's fence, so
  neither process blocks. A buffer goes back to its client once no frame
  that read it is still rendering. With the software renderer, clients
  use SHM.

Measured on an i7-1255U with Iris Xe at 1920×1080, blur 28 (`cargo run
--release -p crystal-comp --example frame_profile [-- --gpu]`; the example
is not kept in the tree, so restore it from git history to measure again). For Vulkan
the first figure is the end-to-end time, including GPU work; the second is
CPU time.

| Frame | Software | Vulkan (end-to-end / CPU) |
|---|---|---|
| Drag a 1152×781 window over the wallpaper | 12.7 ms | 3.0 / 0.4 ms |
| Drag over another window (live blur) | 37.9 ms | 4.9 / 0.7 ms |
| Pointer over stacked glass | 28.1 ms | 3.8 / 0.4 ms |
| Full redraw (accent change) | 14.8 ms | 2.4 / 0.4 ms |
| Terminal full-window scroll | 11.6 ms | 3.6 / 2.0 ms |

### Memory

The budget covers **Crystal itself**: compositor, shell, and notification
daemon, with every buffer and cache they own, including scanout. Apps and
their client buffers are not included.

**Ceiling: 128 MB for one screen at about 1080p.** Bigger screens need more
buffers, so the ceiling grows with total screen pixels. The same rule will
cover extra screens:

```
ceiling = 64 MB fixed + 64 MB × (total screen pixels ÷ 1920×1080)
```

Half of the 1080p ceiling is fixed (code, state, and caches that do not
depend on the screen). The other half scales with pixels.

**Estimated use per item**

| Item | Scales with | 1080p |
|---|---|---|
| crystal-comp code, state, and damage lists | fixed | 7 MB |
| crystal-shell code and state | fixed | 5 MB |
| Glyph cache (two faces, bounded) | fixed | 0.5 MB |
| Icon cache (bounded) | fixed | 0.25 MB |
| Notification history (50, text only) | fixed | 0.1 MB |
| Scanout buffers (two XRGB8888, or XRGB2101010 in HDR) | pixels, per screen | 16.6 MB |
| Shadow framebuffer (software renderer only) | pixels, per screen | 8.3 MB |
| HDR composition buffer (half-float, only while HDR is on) | pixels, per screen | (16.6 MB) |
| Wallpaper buffer | pixels, per screen | 8.3 MB |
| Glass cache (wallpaper blur at ¼ scale) | pixels, per screen | 0.5 MB |
| Shell surfaces (taskbar plus one open panel, double-buffered) | pixels, per screen | 4.3 MB |
| **Estimate** | | **≈ 53 MB** |

**Estimate against the ceiling**

| Screens | Estimate | Ceiling |
|---|---|---|
| 1 × 720p | 34 MB | 92 MB |
| **1 × 1080p** | **53 MB** | **128 MB** |
| 2 × 1080p (planned) | 91 MB | 192 MB |
| 1 × 1440p | 82 MB | 178 MB |
| Phone, 1170×2532 | 95 MB | 155 MB |
| 1 × 4K | 167 MB | 320 MB |
| 2 × 4K (planned) | 319 MB | 576 MB |

The estimate is for SDR. HDR adds its composition buffer (16.6 MB at
1080p, 66 MB at 4K), which still fits the ceiling; it is the price of
blending SDR content exactly as on an SDR display while carrying HDR
highlights, and it is freed when HDR is switched off.

The gap between the estimate and the ceiling is headroom for real-world
overhead (allocator slack, the shell's per-window state, transient blur
scratch). Exceeding the ceiling is a bug, like an idle wakeup.

Each app has its own budget, resident memory excluding its shared window
buffers: Onyx 12 MB, Lattice 16 MB, Refract 12 MB, Beryl 10 MB, Opal
20 MB. Budgets are for **release builds**: a debug build carries several
MB more of its own code, so `crystal-acceptance` enforces the app budgets
only when built with optimisations, and in debug just reports them.

For scale, Windows XP's minimum was 128 MB of RAM for the entire system.

## Cursor

A classic arrow: white fill, a 1px dark outline, and a soft 1px-offset
shadow, 12×19 logical px.

## Later optimizations

The memory budget above already includes what these would save.

- **Drop the software renderer's shadow framebuffer.** The Vulkan renderer
  already repaints straight into the back buffer using buffer age. The
  software renderer keeps the shadow copy because scan-out memory is
  write-combined: reading it back (for live blur and blending) costs about
  52 ms per 1080p frame against 0.7 ms to write it.
- **Draw procedural wallpapers on demand** into damaged regions instead of
  keeping a full wallpaper buffer. Saves another frame per screen.
- **Release buffers on screens that are off.** Free the shadow framebuffer
  and glass cache while a screen is blanked or the lid is closed.
- **One poll set in the inner server.** Clients are still served by one
  thread each. They sleep in `poll`, so an idle desktop stays at zero
  wakeups, and a presented frame wakes only the clients waiting for one.
