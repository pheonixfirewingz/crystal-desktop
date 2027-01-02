# Crystal Desktop — UI/UX Design Specification ("Crystal Glass")

Source of truth for Crystal's look, layout, shell panels, window management, Wayland surface, and efficiency budgets. Priorities (matching `CLAUDE.md`): **1. Energy** (0 idle CPU wakeups) → **2. Memory** (every resident buffer justified) → **3. Looks** (frosted glass, rounded corners, calm motion). When a visual idea violates energy or memory, change the design, not the budget.

## Design Language & Logo

- **Frosted glass:** Apple Liquid Glass–inspired translucent surfaces that blur and saturate what lies beneath, with a bright top specular rim, faint inner edge, darker bottom inner edge, and soft floating drop shadow.
- **Fully adaptive (no light/dark mode):** Wallpaper luminance drives every color; no appearance toggle exists.
- **Familiar ergonomics:** Windows 11 shapes (rounded corners, centered taskbar apps, Start above it, right-side window controls), Hyprland behavior (workspaces 1–9, dwindle tiling, Hyprland defaults), iOS notifications (top-center banners → slide-down centre), and iOS phone navigation (fullscreen apps, bottom home bar, card app switcher, no workspaces).
- **Copy:** Sentence case everywhere; no all-caps labels.
- **Logo:** Front-facing hexagonal crystal point on a 24-unit grid — top `(12, 1.5)`, shoulders `(4.5, 7)` / `(19.5, 7)`, waist `(4.5, 16.5)` / `(19.5, 16.5)`, bottom `(12, 22.5)`, center ridge `(12, 9)`–`(12, 18)`. Six flat polygons (no outline, glow, or per-facet gradient) derived from accent `A`:
  - Top-left `A 28% + white` (`#b9d3fb`), top-right `A 50% + white` (`#86b2f4`), body-left `A 68% + white` (`#5c95ef`), body-right `A` (`#0a66e8`), bottom-left `A 85% + black` (`#0957c6`), bottom-right `A 70% + black` (`#0747a3`).
  - Sizes: 22px (Start button), 20px (beside wordmark), 16px (favicon / app list). Wordmark: "Crystal" in UI semibold, 8px to the right.

## Supported Screens

| Class | Physical | Scale | Logical | Mode |
|---|---|---|---|---|
| Phone (portrait) | 1170×2532 (typical) | 300% | 390×844 | Phone |
| 720p laptop | 1280×720 | 100% | 1280×720 | Desktop |
| 1080p laptop | 1920×1080 | 100% | 1920×1080 | Desktop |
| 1440p | 2560×1440 | 125% | 2048×1152 | Desktop |
| 4K | 3840×2160 | 200% | 1920×1080 | Desktop |

- Desktop minimum: 1280×720 logical; max 4K (3840×2160) per screen. **Phone mode** activates below 640px logical width.
- Scale factors use whole/quarter steps (100, 125, 150, 200, 300%) to keep caches small. Apps running under another compositor keep its exact fractional scale in 120ths (e.g. 120%) without resampling.
- **Multiple screens:** The direct-session backend lights every connected display, each on its own CRTC with its own mode, scale, and page flips, and follows hotplug (DRM uevents). The displays form one desktop: the primary (the main display) at the origin, the others to its right, top-aligned, unless `config.json` places them (`display_position:<connector>` = `"x,y"`, logical; `display_scale:<connector>` like `display_scale`). The main display is the one chosen in Refract › Displays (`main_display` = its connector) while it is connected, else a built-in panel, else the first connector. As on Windows, making another screen the main one moves the full taskbar, the origin, and the login screen there and nothing else: every screen keeps its place, scale, HDR, workspace, and windows, and the pointer stays where it is. When the main display is unplugged the next screen stands in for it until it is back. A screen's own `display_scale:<connector>` and `hdr:<connector>` apply whether or not it is the main one; the plain keys are the main display's while it has none. Touch and pen input maps to the built-in panel, main or not. Each is a `wl_output` (`xdg_output` gives its position), and a surface enters the outputs it overlaps and prefers the largest of their scales. Each screen owns its scale and glass cache. One wallpaper covers every screen, drawn at each one's size; a wallpaper per screen is deliberately not supported. Rotation and mirroring come after 1.0. Every screen has its own taskbar (`crystal_shell_v1.screens` tells the shell each screen's work area and workspace). The main screen's has everything: pins, workspaces, tray, status, and clock; the others show only Start and the apps with a window on that screen (pins stay on the main screen); Start, Quick Settings, and the other popovers open on the screen they were opened from. Refract › Displays › Arrangement shows every screen as a tile to drag beside the others — or select with `1`–`9` and move with `Shift+Arrows` — (it always lands sharing an edge, never covering another, edges lining up when close), so the pointer crosses where the screens touch; it writes `display_position:<connector>` for each screen and the selected screen's scale and HDR switch, and the compositor lays the screens out again at once. On the login screen only the primary shows the greeter; the others stay black. Workspaces are global Hyprland numbers (one screen each; new screen gets lowest unused; `Super+1…9` focuses across screens; `Super+Shift+1…9` moves across screens). Focus follows pointer across screens (`Super+1…9` onto another screen moves the pointer there); a window dragged onto another screen joins the workspace it shows; windows on an unplugged screen move to the remaining active display's workspace (falling back to the primary), with surfaces leaving the unplugged output and entering the remaining one before `wl_registry.global_remove` (and `wl_fixes.ack_global_remove` accepted per registry) so Wayland clients stay alive across hot-unplug. Banners/centre appear on focused screen (single notification list, planned); blanked/closed-lid screens draw nothing.

## Color Tokens & Glass Material

| Token | Bright side (clear glass) | Dim side (smoked glass) |
|---|---|---|
| `glass` (body tint over blur) | `rgba(255,255,255,0.46)` | `rgba(28,30,40,0.48)` |
| `glass hi` (top of gradient) | `rgba(255,255,255,0.72)` | `rgba(60,64,80,0.55)` |
| `glass strong` (no-blur fallback) | `rgba(248,249,252,0.86)` | `rgba(30,32,42,0.86)` |
| `rim` (top highlight, 1px) | `rgba(255,255,255,0.95)` | `rgba(255,255,255,0.22)` |
| `edge` (inner border, 1px) | `rgba(20,30,60,0.11)` | `rgba(255,255,255,0.11)` |
| `shade` (bottom inner edge, 1px) | `rgba(20,30,60,0.06)` | `rgba(0,0,0,0.25)` |
| `shadow` | `rgba(24,32,64,0.18)` | `rgba(0,0,0,0.45)` |
| `hover` | `rgba(20,30,60,0.07)` | `rgba(255,255,255,0.09)` |
| `press` / selected | `rgba(20,30,60,0.12)` | `rgba(255,255,255,0.15)` |
| `window glass` (frame, title bar, sidebars) | `rgba(246,247,250,0.50)` | `rgba(26,27,34,0.52)` |
| `window read` (text areas) | `rgba(250,251,253,0.92)` | `rgba(22,23,29,0.92)` |
| `window page` (bubble layout whitespace) | `rgba(250,251,253,0.15)` | `rgba(22,23,29,0.15)` |
| `window panel` (text bubbles) | `rgba(252,252,254,0.86)` | `rgba(32,33,41,0.86)` |
| `window` (solid fallback) | `#f6f7fa` | `#1c1d23` |
| `window 2` (solid panel fallback) | `#eceef3` | `#25272f` |
| `text` / `text 2` / `text 3` | `#15171c` / `#4f5462` / `#676c75` | `#f2f3f6` / `#b4b8c3` / `#8d919c` |
| `accent` (configurable) / `on accent` | `#0a62e0` / `#ffffff` | `#4c96ff` / `#06142b` |
| `close hover` | `#c42b1c` | `#c42b1c` |
| `ok` / `warn` / `error` | `#127a3e` / `#a85500` / `#c2271e` | `#3ad07a` / `#ffad33` / `#ff5c50` |

- **Accent presets:** system blue, violet `#7b5cff`, rose `#d9407a`, amber `#e0702a`, jade `#16a072`, graphite `#5b6474`. Custom `accent` overrides the side's accent with white text.
- **Glass draw order:** (1) Backdrop blur (config `blur`, default 28px radius), 1.7× saturation boost, alpha-masked; (2) Vertical tint gradient from `glass hi` at top to `glass` at 46%, then flat `glass`; (3) 1px top `rim`, 1px `edge` outline, 1px bottom `shade`; (4) Floating shadow `0/12`, blur 32, spread −8, `shadow`. With `blur: 0`, `--no-blur`, or Power saver: skip step 1 and fill flat `glass strong` (windows use `window` / `window 2`).
- **Adaptive look** (computed only on wallpaper/output change, never per frame):
  1. Measure mean luminance `L` (0–1) of the ¼-scale glass cache under each surface.
  2. Pick side: `L > 0.5` bright, `< 0.5` dim, with hysteresis (switch to dim `< 0.45`, to bright `> 0.55`).
  3. Mid-brightness shift `k`: bright `clamp((0.85 − L) / 0.35)`, dim `clamp((L − 0.15) / 0.35)`:

| Token | Bright side (`k = 0 → 1`) | Dim side (`k = 0 → 1`) |
|---|---|---|
| `glass` | `white` → `rgb(236,241,250)`, α `0.46 → 0.60` | `rgb(28,30,40)` → `rgb(50,53,66)`, α `0.48 → 0.62` |
| `glass hi` | `white` → `white`, α `0.72` | `rgb(60,64,80)` → `rgb(80,84,100)`, α `0.55` |
| `window glass` | `rgb(246,247,250)` → `rgb(234,239,248)`, α `0.50 → 0.64` | `rgb(26,27,34)` → `rgb(46,48,58)`, α `0.52 → 0.66` |
| `window page` | `rgb(250,251,253)` → `rgb(236,241,250)`, α `0.15 → 0.27` | `rgb(22,23,29)` → `rgb(40,42,50)`, α `0.15 → 0.27` |

  4. Card/reading shade from composited backdrop brightness `B` using `grey(v) = [clamp(x−3,0,255), x, clamp(x+7,0,255)]` (`x = round(v×255)`): bright cards `B + 0.10` (`0.80–0.97`), read `B + 0.14` (`0.90–0.98`); dim cards `B + 0.06` (`0.14–0.36`), read `B − 0.02` (`0.08–0.20`).
  5. Text adaptation: glass/window/card uses side `text`; desktop icon labels/glyphs sample each icon's wallpaper area + opposite-tone halo; accent fills use `on accent`; wallpaper thumbnails use their own brightness. Acceptance: every visible text element must sit on the right side of 0.5 luminance for its surface.
- **Keeping glass cheap:** Wallpaper is blurred once at ¼ resolution (~0.5 MB at 1080p) and cached. Live blur runs at ¼ resolution only where glass overlaps a window (software renderer retains each live region's ¼-scale source and expands damage by ~44px blur reach at 28px blur, bit-identical to full recomposition; new/moved/GPU regions recompose whole). Taskbar sits over wallpaper and never needs live blur. The software contrast clamp runs on the ¼-scale rows before upsampling (within 3 levels of clamping every pixel, as the GPU does).
- **Frosted windows:** Frame/title bar/sidebars use `window glass` (50–52% tint + `rim`). Body text uses `window read` (92% tint over glass → ~4% backdrop). Bubble layouts (Refract, Lattice) use `window page` (15%) whitespace + `window panel` (86%) bubbles. Body text must meet WCAG AA (4.5:1) over every shipped wallpaper. **Exception — Onyx (`apps.md`):** single 72% `window` layer over blur, no reading layer or title-bar divider; solid under Increase contrast / Reduce transparency.

## Icons

- **Set:** ~40 Font Awesome Free 6 Solid glyphs (+ Brands Bluetooth), CC BY 4.0 (attributed in Refract › About), shipped as SVG paths and rasterized once per size into a bounded cache. No tile backgrounds, gradients, or gloss.
- **UI icons:** Colored with `text`, `text 2`, or `on accent`.
- **App & category icons** (adapted via `Tokens::icon_color`: bright side relative luminance ≤ 0.145, dim side ≥ 0.22):

| Item | Glyph | Base color | Item | Glyph | Base color |
|---|---|---|---|---|---|
| Onyx | `terminal` | `text` | Notifications | `bell` | `#e5483e` |
| Lattice | `folder` | `#3d8bf2` | Crystal (system notif) | `bell` | `accent` |
| Refract | `gear` | `text 2` | Power / Battery | `battery-three-quarters` | `#22a85a` |
| Beryl | `pen-to-square` | `#f0a01c` | Network | `wifi` | `#2f8ae6` |
| Opal | `opal` (custom oval) | `#a855f7` | Displays | `display` | `#2f7cf0` |
| Appearance | `circle-half-stroke` | `text` | About | `circle-info` | `text 2` |
| Desktop & Windows | `table-columns` | `text` | CPU (usage) | `microchip` | `text` |
| Wallpaper | `image` | `#17a2e6` | Memory (usage) | `memory` | `text` |

- **Sizes:** 20px in 26–28px taskbar cell, 30px in banners/notification cards/Start, 14–15px in sidebars/title bars, 36px in file grids (centered in square boxes). Window controls stay 1.4px line glyphs; layout toggles use small diagrams.
- **Third-party app logos:** Desktop entry `Icon=` (or window `app_id`) PNG or SVG from hicolor/`pixmaps` (via `icon-theme.cache` when current; the AppImage helper is killed after 5s), drawn 24px in 26px (taskbar) or 28px (Start) boxes. `app_id` matches desktop id exactly, or by last dotted segment if one side has no dots and uniquely matches. Decoded once on first window or top-24 Start results, ≤48px box-filtered, capped at 48 (Start frees unused on close). Fallback: `xdg_toplevel_icon_v1` pixels/name, else generic window glyph.

## Typography, Formatting, Geometry & Cursor

- **Faces:** UI **Geist** (SIL OFL; fallbacks Adwaita Sans, Cantarell, system sans; `CRYSTAL_FONT` override); terminal **Geist Mono** (fallback JetBrains Mono). Two faces, bounded glyph cache. Tabular figures for live digits (clock, battery, counters).
- **Formatting:** Sizes use IEC binary units via `crystal_ui::format::format_bytes` (`512 B`, `1.5 KiB`, `340 MiB`, `48.2 GiB`; one decimal < 100, `.0` dropped except taskbar memory `5.0 GiB` for stable width). Folder listings sort naturally, case-insensitive (`file2` before `file10`).

| Token | Size / Weight | Use |
|---|---|---|
| `micro` | 10px / 600 | unread badges, taskbar battery indicator |
| `caption` | 11px / 400 | timestamps, secondary taskbar text |
| `note` | 11.5px / 400 | footnotes, dense table cells (Quartz) |
| `small` | 12px / 400 | notification bodies, pills, taskbar clock, calendar |
| `body` | 13px / 400 | default text, menus, title bars |
| `label` | 13px / 600 | notification titles, section headers |
| `subhead` | 15px / 600 | dialog/popover headers, toolbars, compact action sheets, metric headlines |
| `title` | 20px / 600 | settings page titles |
| `heading` | 22px / 700 | Quartz page headers, hero figures |
| `clock` | 52px / 300 | notification centre clock |

- **Geometry:** 4px spacing grid · window radius 12px (0 maximized/fullscreen/phone) · taskbar radius 16px (22px phone) · popover radius (Start, Quick Settings) 18px · notification centre radius 26px · banner / card radius 20px / 18px · button & field radius 10px · tiling gaps 10px outer & between windows.
- **Cursor:** Classic arrow, white fill, 1px dark outline, 1px-offset shadow, 12×19 logical px.

## Taskbar

No top bar (saves 32px and a surface); clock and status live in the taskbar, notifications use the top edge.

- **Box:** 48px high, floats 8px from bottom and sides, 16px radius, glass + shadow, reserves 64px. Three-column grid with equal left/right widths so the center stays centered.
- **Left:** Workspaces 1–5 plus any occupied/active higher workspace (24px pill in `text 3`, 4px dot when occupied, 36px `accent` pill when active; scroll switches), 1px divider, layout mode button (toggles tiling/floating).
- **Center:** Start button (22px logo), pinned apps (`taskbar_pins` in `config.json`: default Onyx, Lattice, Refract, Beryl, plus program paths launched via `crystal_ui::runner` or `crystal-lattice --run` when confirmation is needed; missing pins hidden; filename prefix matches window `app_id`), then unpinned running apps. Cells are 44×40 around a 26px icon tile.
  - **Indicators:** 6×3 pill (`text 3`, 3px above bottom); focused grows to 16×3 `accent`; unsolicited `xdg_activation_v1` shows 16×3 `warn` until focused.
  - **Actions:** Click launches/focuses/switches workspace/cycles windows (minimizes single focused window in floating mode). Middle-click opens new window. Right-click opens menu (New window, Pin/Unpin, Move left/right for pins, Close window).
  - **Hover wave (desktop):** Hovered app scales 1.20× and lifts 3.5px; neighbors ~1.08× / 1.4px over 140ms (`ease_out`); indicator grounded, hit targets fixed. Start scales 1.08× in place. Paused during drag; 0 idle wakeups.
  - **Popover shimmer:** Opening a taskbar popover with motion+glass sweeps a subtle diagonal refraction sheen (`sin(π·t)`).
  - **Reorder:** Dragging a pin >8px slides neighbors aside and saves `taskbar_pins` (hidden pins keep slots; unpinned apps cannot drag; phones use long-press menu).
- **Reading indicator (right, first):** Shown only via compositor `crystal_shell_v1.a11y_reading` (stays 5s after last read/action; apps cannot draw/hide it, `accessibility.md` I8): 14px `accent` universal-access figure (screen reader) and/or robot (AI connection). The robot is a button that ends every AI connection session.
- **Right:** Block sleep eye toggle → Usage applet (desktop only) → Status button (DND moon when on, Wi-Fi, VPN shield when up, volume, battery+%) → Clock button (time over short date + left unread badge).

## Start Menu

- **Trigger & box:** Start button, Super tap, or `Super+R`. 600px wide, centered 8px above taskbar, 18px radius, glass, 20px padding. Esc, click outside, or Start closes.
- **Search:** 40px field (12px radius, `hover` fill), auto-focused. Typing replaces body (fixed height, scrollable — never resizes surface) with: apps, settings actions, and files (recent + up to 6 home matches by name or text contents when Privacy & Security enables it). Index (`~/.cache/crystal/search-index`) rebuilds at idle priority when >30m old on open; searches stream on a worker thread. Arrows + Enter run selection. `Exec` supports GLib-style single and double quotes.
- **Body & footer:** 6-column grid of 44px pinned tiles; 2-column recent files list (32px type icon, name, folder). Footer: user avatar (or `accent` disc with `on accent` initial) + name on left; power menu on right (Lock, Sleep, Switch user [Crystal login manager only], Log out, Restart, Shut down; Sleep/Restart/Shut down act on hardware only in DRM sessions, else end session).

## Quick Settings & Usage

### Quick Settings
- **Trigger & box:** Status button or `Super+A` (360px wide, 8px above taskbar & right edge, 18px radius, glass, 16px padding). Phone: right status strip (width − 16px below strip). 160ms fade + 8px rise.
- **Layout (top to bottom):**
  1. **Toggle tiles** (2/row, 14px radius, 30px round icon chip turning `accent` when on): **Wi-Fi** (SSID / "Off"), **Bluetooth** ("On" / "Off"), **Do not disturb** ("Banners muted" / "Off"), **Power saver** ("No blur or motion" / "Off"; disables blur/motion, caps at 30 Hz, auto-enables at 15% battery), **VPN** (shield, shown once a VPN is saved; toggles active, else `vpn` in `config.json`, else first by name; states: name, "Connecting…", "Off", "Sign in from Settings"), **Hotspot** (share icon, shown once Refract › Network created one; states: name, "Starting…", "Off", or reason; stops when shared uplink drops).
  2. **Sliders & device batteries:** Brightness (sun) and Volume (speaker, muted at 0). Below: one 12px caption row per connected BlueZ `Battery1` device (kind icon, name, right-aligned % in `text 2`, `error` ≤15%); hidden when none.
  3. **Window layout:** Tiling and Floating radio cards with small diagrams (2px `accent` ring + faint fill on selected). Hidden on phones.
  4. **Footer:** Battery icon, %, time left ("84% · about 6 h 10 min left"); Settings (Refract) and Power buttons on right.
- **Energy:** Kernel netlink uevents for battery/backlight (bursts or unchanged battery reports mute listener until next minute boundary), PulseAudio subscribe for volume, inotify on `config.json`, NetworkManager manager/active/profile D-Bus signals (no AP chatter), BlueZ `Battery1` signals (no signal-strength redraws). Drawn on open, redrawn on change; slider drags damage only the slider row.

### Usage Panel
- **Trigger & box:** Desktop-only tray applet (`7.0%` / `5.7 GiB` stacked). Click opens 320px panel, 8px above taskbar, right-aligned, same glass/radius/padding/motion as Quick Settings.
- **Layout:** (1) **CPU** (microchip, %, `accent` bar); (2) **Memory** (memory icon, `used / total` where `used = MemTotal − MemAvailable`, bar); (3) **Apps** (up to 6 user processes grouped by app — compositor+shell = "Crystal", excluding AppImage mount daemons — ranked by private Pss memory of anonymous + shm pages, excluding file pages; shows glyph, name, CPU%, memory).
- **Energy:** Closed tray samples `/proc/stat` and `/proc/meminfo` on the minute boundary (mains and battery) and redraws only on text change. Open panel refreshes every 2s with `/proc` scans. Timer off on phones.

### Block Sleep
- Eye toggle between the reading indicator and the usage applet (`accent` when active; shows OSD pill "Sleep blocked" / "Sleep allowed"). Holds a `systemd-logind` `idle:sleep` block inhibitor fd (0 wakeups, auto-released on exit) and disables compositor idle blanking. Persisted as `block_sleep` in `config.json`; searchable in Start.

## Notifications, Level OSD & Crash Reports

- **Banners:** Top-center, 10px from edge, 380px wide, 20px radius, glass; 30px glyph, app name, `now`, bold title, ≤2 lines body. Stays 5s (3/5/8s in Refract) on **one deadline timer** (no countdown bar). Hover pauses timer and shows top-left ✕; swipe up >24px (lifts on release) or ✕ sends to centre; click opens app & removes. One banner at a time (new replaces old straight to centre). DND suppresses banner and alert sound (Crystal/Chime/Pop/None). Enter 280ms 24px drop+fade, exit 220ms 30px lift+fade (no scale). Opening centre moves showing banner into it.
- **Payload & history:** ≤3 action buttons (`ActionInvoked`/portal `buttons`; `default` = card click; `resident` stays); `inline-reply` opens centre with reply field (`NotificationReplied`); `image-data`/PNG `image-path` 44px thumb (≤128px stored, newest 8 only); `value` hint 4px accent progress bar; urgency (low = silent to centre, critical = bypasses DND, no deadline, `error` ring); `transient` drops after banner. Signals (`NotificationClosed`, `ActionInvoked`, `NotificationReplied`) go only to sender. History capped at 50 text-only items in `$XDG_STATE_HOME/crystal/notifications.json` (restored items have no actions; `muted_apps` dropped on D-Bus thread; bursts coalesce). Lock screen shows count, newest 3 ("App: Title"), or nothing.
- **Level OSD:** Compositor intercepts volume/mic-mute/brightness keys from all keyboard-like/Consumer Control/Video Bus/vendor hotkey devices via `crystal_shell_v1.media_key` (never sent to apps). Steps 5% (volume up unmutes, max 100%; brightness respects min backlight; ~8/s repeat). 260px glass pill, popover radius, above taskbar (below phone status strip), level glyph + accent bar + % / "Muted" / "Microphone on/off" (or "No sound output" / "No microphone" / "No adjustable backlight"). 1.5s single deadline timer, 8px rise+fade, optional tick sound, writes `config.json` once on dismiss.
- **Notification centre:** Clock button, `Super+N`, or phone left status strip. 420px wide (1.75× if desktop text >130%), 26px radius, glass, 18% black `scrim`. Clears unread badge.
  - **Header:** Locale short date over 52px light clock; clicking date toggles **Today** view (month calendar with accent event days, EDS/local CalDAV week agenda, world clocks, opt-in Open-Meteo weather ≤30m, timer [1/5/10/25m showing end time], daily alarm; timer/alarm ring as critical notifications).
  - **Clearing & Media:** "Notification Centre" + 32px round ✕ (26px on groups; scales up to 2× with text size). **Now playing** (MPRIS via D-Bus signals; also in Quick Settings and lock screen).
  - **List:** Grouped by app newest first; groups of 2+ collapse to a stack ("N more from App" + ✕; click expands with ⌃). Relative times computed once on open. Empty state uses `empty_state` (26px `text 3` icon, centered `text 2` text, 28px v-pad, optional 12px hint — shared with Clipboard and Lattice).
- **Crash reports:** Watches systemd-coredump via inotify (0 idle wakeups). Reports windowed apps and `crystal-*` (replaces repeat crash for same app; click reopens app or opens `$XDG_STATE_HOME/crystal/crashes/` for compositor/shell). Saves `coredumpctl info` for `crystal-*` (newest 20 kept). Collected 2s after crash (retries 5/15/60s via single deadline timer).

## Login Screen & First-Run Setup

- **`crystal-greeter`** runs `crystal-comp --kiosk` on boot VT (and free VT for user switching): single fullscreen surface, no shell, default wallpaper, 64px clock + date, 380px glass card (20px radius).
- **Login card:** User picker (36px avatars, 4/row, scrolls >2 rows, Tab cycles), 72px selected avatar ("Logged in" badge), PAM Password/prompt field with eye reveal button, **Someone else…** (first field if no users listed; Esc returns), status/error text, session picker (4/row when >1 installed), **Log in**. Keyboard layout cycler; network status (Wired, Wi-Fi, Wi-Fi is off, Offline via rfkill/link). Bottom-right: Sleep, Restart, Shut down (over `org.freedesktop.login1` D-Bus for logind/elogind with `crystal_sys::power` fallback); bottom-left: **Back** (user switching). Root daemon handles PAM (`pam_systemd.so` / `pam_elogind.so` + `XDG_RUNTIME_DIR` fallback) and session launch.
- **First-run setup** (460px card, "N of 6" or "N of 7" when disk encryption setup is present, active only while no user account exists): 1. Welcome (`localectl` / `locale -a` language) → 2. Keyboard → 3. Wi-Fi (`nmcli`, skippable; the UI scans, the root daemon joins because saving a shared connection needs an administrator; password via stdin, 1 scan/connect with deadline, rescan keeps selection) → 4. Time zone → 5. Your account (full name, suggested username, password ×2 with eye, `/usr/share/pixmaps/faces`) → 6. Privacy (Location & Weather, both off) → 7. Security (optional, offered when `/usr/bin/crystal-secure-setup` is installed: generates a LUKS recovery key with optional TPM2 + PIN enrollment, passing `NEWPIN` via environment to the root daemon and showing the recovery key cleanly before login). Lists support Up/Down/PgUp/PgDn/Home/End. Finish runs `crystal-admin add-user` (admin), saves settings (D-Bus `locale1`/`timedate1` with direct `/etc/*` fallbacks), and returns to login card.

## Screen Capture

- Pixels leave the compositor exclusively via `crystal-capture` over a compositor-created `crystal_capture_v1` socket on fd 3 (`CRYSTAL_CAPTURE_FD`, root-owned binary next to `crystal-comp`, allowlisted env, max 8 `connect` socket pairs). No third-party capture protocol exists.
- Unprivileged launches (D-Bus portal activation, `--record`) request the compositor via `crystal_capture_launcher_v1.launch` (non-sandboxed clients) and exit; max 4 instances, 1 portal, 1 recording.
- **Always prompts** (no permission-store grant).
  - **Print (`Screenshot`):** Screen / Window / Region + delay (now, 3s, 5s) → frozen-frame editor (Pen/Box in red, Undo, Copy `image/png`, Save to `~/Pictures/Screenshots` with non-overwriting `(2)` suffix).
  - **Portal (`--portal`, root-owned `xdg-desktop-portal` only):** `Screenshot`, `PickColor` (clicked pixel only), `ScreenCast` (PipeWire `Video/Source` via GStreamer `pipewiresink`; prompts run off the D-Bus loop).
  - **Recording (`--record`):** GStreamer VP8/WebM else H.264/MP4 to `~/Videos`, taskbar stop icon, 30s finish timeout.
- **Energy:** ScreenCast sends frames only on compositor redraw (≤15 fps, next-change flag; still screen wakes neither process). Recording requests 15 fps with changed-only flag (unchanged skips read-back/copy). Frames go from the compositor's memory file into GStreamer's pipe (1 MiB, read in 1 MiB blocks) without a copy in `crystal-capture`: two files in turn, 16 MiB at 1080p instead of one file and a heap copy.

## Input Methods, Emoji Picker & Other Apps' Look

- **`crystal-ime`** (root-owned, allowlisted env) gets exclusive `zwp_input_method_v2` and `zwp_virtual_keyboard_v1`; apps speak `zwp_text_input_v3`. Password/PIN fields bypass IME entirely.
- **Engines:** Fcitx5 or IBus (`input_method`: `auto` [Fcitx5 first], `fcitx5`, `ibus`, `none`), verified root-owned binary (`fcitx5`/`ibus-portal`) addressed by unique bus name. Inline preedit + glass candidate popup (click picks; 300ms timeout forwards key to app). X11 sets `XMODIFIERS` (`@im=fcitx`/`@im=ibus`) and connects once Xwayland runs (`OpenX11Connection` / `ibus-x11`). Session sets `GTK_IM_MODULE=wayland`, `QT_IM_MODULE=wayland`. Without an engine, `crystal-ime` runs on demand for `Super+.` and exits on close; with one, it sleeps in a single poll. Fallback fonts load lazily.
- **Crystal apps:** `TextArea`/`TextField` participate automatically; custom entries use `App::text_entry`; Onyx shows preedit above candidates.
- **Emoji & symbols (`Super+.`):** 376×420 glass popup at caret (or upper-middle "Enter copies" to clipboard): prefix search, tabs (Recently used [32 in `$XDG_STATE_HOME/crystal/emoji-recent`], emoji groups, Text Symbols), 8-column grid, full keyboard navigation.
- **On-screen keyboard:** Hosted inside `crystal-ime` on a bottom-docked `InputPopup` surface (`320–760 × 236` logical px, clearing the 24px phone home bar in phone layout; candidate strips stay above it). Auto-enabled in phone layout, 2-in-1 tablet mode (`LIBINPUT_SWITCH_TABLET_MODE`), and touch sessions (hidden again on physical keyboard input), plus `zwp_text_input_v3` `show_input_panel`/`hide_input_panel` hints. QWERTY, one-shot Shift / Caps Lock, `?123` symbols, and a 3×4 numeric keypad for numeric/phone/PIN fields; commits text via `zwp_input_method_v2.commit_string` and editing/nav keys (Backspace, Enter, Tab, arrows) via `zwp_virtual_keyboard_v1`, with zero idle wakeups.
- **Other apps' look:** Live via shell-served `org.freedesktop.portal.Settings` (`color-scheme`, `accent-color`, `contrast`) and `org.gnome.desktop.interface` (`cursor-theme`, `cursor-size`, `text-scaling-factor`); startup via GTK 3/4 `settings.ini` (`gtk-cursor-theme-size`, `gtk-xft-dpi`) + `crystal-colors.css`, `kdeglobals`, `~/.icons/default`, and non-default `XCURSOR_SIZE` / `QT_FONT_DPI`.

## Window Management & Keyboard Shortcuts

- **Layouts:** Global **Tiling** (Hyprland dwindle, 10px gaps) or **Floating** (Windows). Toggle via taskbar, Quick Settings, Refract, desktop menu, Start, or `Super+Shift+Space` (1.1s OSD pill). Tiling→floating keeps rectangles; floating→tiling animates and remembers floating rects. Per-window float/tile via title bar menu; floating sits above tiles; tiled maximize is remembered for floating; fixed-size (`min == max`) always floats.
- **Dialogs & tab tear-out:** `xdg_toplevel.set_parent` floats centered over parent (0×0 initial configure), raised with parent; `xdg_dialog_v1` modal steals focus (parent still gets pointer events); fullscreen on phones. `xdg_toplevel_drag_v1` attaches dragged window to pointer at app offset (floats if tiled, never drop target, stays where dropped).
- **Window frame:** SSD for `zxdg_decoration_manager_v1` server-side apps; CSD/no-decor apps are cropped to window geometry + floating shadow + compositor move/resize. 30px transparent title bar over `window glass` + 1px `edge` line, 16px glyph/`xdg_toplevel_icon_v1` at `x=10`, 12.5px title (`text` / `text 2`), three 40×30 right controls (12px line glyphs; `hover`; `close hover` white; tiled shows close only). 1px `edge` ring; focused tiled adds 1.5px `accent` ring. Double-click maximizes/restores; right-click opens window menu.
- **Resize:** Invisible border 8px outside, 5px inside Crystal frame (0 inside CSD), 16px corner grab + 16px bottom-right inner square, or `Super+right-drag`. One in-flight `resizing` configure at a time; opposite edge anchored to committed size.
- **Snapping (floating):** Edge halves, corner quarters, top maximize, 400ms maximize-hover **Snap Layouts** popover (50/50, 60/40, 3-column thirds, 2×2 quarters), translucent accent preview.
- **Extras:** **Always on top** (`Super+P`, above normal windows, below panels/popups/fullscreen), **Picture-in-Picture** (`Super+Shift+P` or auto, compact bottom-right floating AoT), **Show desktop** (`Super+D`, right-edge taskbar strip, hot corner), **Window rules** (`config.json`, match `app_id` / `xdg_toplevel_tag_v1` → workspace, floating, geometry, AoT, PiP, opacity), **Session restore** (`xdg_session_manager_v1` / `xx_session_manager_v1` + fallback), **Hot corners** (Overview, Start, Quick Settings, Notification centre, Show desktop, Lock screen).
- **Tiling & workspaces:** Drag title bar / `Super+drag` over tile swaps; `Super+Shift+Arrows` swaps; `Super+J` flips split. Workspaces 1–9 slide horizontally in 240ms. 3- and 4-finger touchpad swipes step workspaces horizontally and toggle Overview vertically (unless inhibited via `zwp_keyboard_shortcuts_inhibit_v1`).
- **Window switcher (`Alt+Tab`):** MRU row of all workspaces over blurred wallpaper (120ms hold delay, 120ms settle); cards ≤200px tall × 140–340px wide, selected on `accent` plate (16px radius, 12px pad, 2px `accent` border), 15px title below. Shrinks to 40% then scrolls. Tab/Arrows/Enter/Esc/Delete/hover.
- **Overview (`Super+Tab`):** Full-screen Task View (160ms glide): active workspace window grid (≤720px wide, 40px gap) + bottom desktop band (`shade`, 1px `edge`, 1/8-screen 72–120px cards, "Desktop N", `accent` active ring, **New desktop** +). Typing opens 320×36px `accent` search pill filtering all workspaces. Drag window onto desktop card to move; middle-click/Delete closes.
- **Live thumbnails:** Compositor-drawn, max 128 windows, only on-screen cards hold thumbnails (freed on close). SHM cut on open & commit ≤10 Hz; GPU dma-buf sampled directly (software falls back to glyph card).
- **Idle windows:** With the GPU renderer and one display, an SHM app window of ≥1 MiB that has not drawn for 10 s keeps its pixels losslessly packed (one timer per idle spell, none after). They are unpacked only for a new thumbnail, a partial redraw, or an upload the GPU does not hold.
- **Scrolling windows:** A Crystal app tells a scrolled frame as its last one with an area moved (`crystal_scroll_v1.scrolled`), with the small changed pieces packed together in the pool. With the GPU renderer and one display, a window of ≥1 MiB is not read again from the second such frame in a row: the GPU copies its texture, moved, into a second one (freed 750 ms after the last step) and gets only the changed pieces, and the compositor keeps its last whole copy plus those pieces (`inner/patched.rs`), read whole again after 16 moves or a window's worth of pieces. Otherwise the compositor moves its own copy and uploads the damage.

| Keys | Action | Keys | Action |
|---|---|---|---|
| `Super` (tap) / `Super+R` | Start / Start search | `Super+Shift+Space` | Toggle tiling ↔ floating |
| `Super+T` / `Super+E` / `Super+B` | Onyx / Lattice / Browser | `Super+A` / `Super+N` | Quick Settings / Notif centre |
| `Super+C` / `Super+F` / `Super+J` | Close / Fullscreen / Flip split | `Super+Shift+T` | Focus taskbar (Tab/Enter/Esc) |
| `Super+V` | Clipboard history (secrets w/ `x-kde-passwordManagerHint` excluded, cleared w/ app or 45s) | `Alt+Tab` / `Alt+Shift+Tab` | Window switcher (desktop) |
| `Super+Arrows` | Move focus | `Super+Tab` | Overview (desktop) / app switcher (phone) |
| `Super+Shift+Arrows` | Swap (tiling) / snap (floating) | `Super+D` | Show desktop |
| `Super+1…9` / `Super+Shift+1…9` | Go to / send to workspace | `Super+P` / `Super+Shift+P` | Always on top / PiP |
| `Super+Scroll` | Prev / next workspace | `Super+Ctrl+1…4` | Snap TL / TR / BL / BR quarter |
| `Super+drag` / `Super+right-drag` | Move or swap / resize floating | `Super+=` / `Super+-` | Magnifier zoom in / out |
| `Super+.` / `Super+Space` / `Esc` | Emoji / XKB layout / Close panel | `Super+Ctrl+Enter` / `Super+Alt+key` | Screen reader toggle / commands (`accessibility.md`) |

- **Right Alt:** Acts as Super (`right_alt_super`: `auto` only when no layout uses AltGr; `always` / `never`).
- **GlobalShortcuts portal:** Requires user **Allow** prompt per `BindShortcuts`; triggers must include Ctrl, Alt, or Super.
- **Locking:** Revokes keyboard/pointer from windows and sends releases; held lock-screen keys never leak on unlock.

## Phone Layout (<640px Logical)

- **Rules:** No workspaces (`Super+1…9` disabled; desktop assignments preserved). One fullscreen app at a time between status strip and home bar (no title bar/radius). No floating windows (all floating controls hidden; Refract shows "Window layout: Full screen"). Top **status strip** 36px glass (left time+unread → centre; right DND/Wi-Fi/battery → Quick Settings). Panels span width − 16px.
- **Home screen & dock:** Wallpaper + desktop icons + 56px **dock** (22px radius, Start + apps). When an app is active, dock slides away (220ms) leaving a 134×5 **home bar** (`text` 70%) centered in a 24px bottom strip.
- **Home bar gestures:** Handled natively as touch (without pointer emulation, leaving pointer fallback for mouse testing). Short swipe up (24–140px) → home (app shrinks/rises with finger); long swipe up (>140px) or tap → app switcher (also native touch); sideways (>60px) → prev/next app; `Super+Tab` → toggle switcher.
- **App switcher:** Full-screen blurred backdrop, horizontal snapping MRU cards (66% width, 22px radius, shadow, glyph+name). Tap opens, swipe up closes, tap empty goes home, Esc returns, arrows/Enter/Delete work; closing last card or in-app close goes home. Cards are static snapshots scaled once within ±2 of selection (≤64 apps, ≤5 snapshots, freed on close).

## Context Menus & Properties

One shared menu model (header, optional quick-action strip, items; strip actions never repeat as rows; empty dividers collapse). Keyboard nav: Up/Down/Tab/Shift+Tab, Home/End, Enter/Space, Right (submenu), Left/Backspace (back), Esc.

- **Desktop (Windows 11):** Glass, 14px radius, 6px pad, 220–320px wide, 8px screen inset. Quick-action strip: four 44×34 icon buttons (Cut, Copy, Rename, Delete; tooltips include shortcut). Rows: 32px high, 10px h-pad, 16px icon/check, label, `text 3` shortcut (`error` destructive, 40% disabled). Hover opens submenu flyout.
- **Phone (iOS action sheet):** 480ms long-press (≤8px drift), rises 260ms over 30% black scrim, 8px edges: 36px header, four 60px strip buttons (icon over label), 50px grouped rows (16px label left, icon right, 6px group bands), 54px `accent` semibold **Cancel** button. Submenus slide in with back row.

| Context | Items |
|---|---|
| File / folder | Strip: Cut, Copy, Rename, Delete · Rows: Open · Open in new window/tab (folders) · Open with ▸ · Compress to ZIP · Copy path · Add to Places (folders) · Pin/Unpin taskbar (programs) · Properties |
| Trash item | Restore · Delete forever · Properties |
| Empty folder | View ▸ (Grid, List, Show hidden) · Sort by ▸ (Name, Date modified) · New ▸ (Folder, Text file) · Paste · Empty Trash (Trash) · Open terminal here · Properties |
| Places entry | Open · Open in new window · Remove from Places · Empty Trash (Trash) · Properties |
| Empty desktop | View ▸ (Large/Medium/Small icons, Show desktop icons, Snap to grid, Show hidden) · Sort by ▸ · New ▸ · Paste · Open terminal · Open files · Switch tiling/floating (desktop) · Change wallpaper · Display settings · Personalize |
| Desktop Trash | Open · Open in new window · Empty Trash · Properties |
| Window title bar | Float/Tile · Maximize · Fullscreen · Move to workspace N · Close |
| Taskbar app | New window · Pin/Unpin taskbar · Move left/right (pins) · Close window(s) |

- Paste shows item name (`Paste "notes.txt"`), disabled when empty; cut items draw at 50% opacity. Lattice supplies desktop file actions (disabled if unavailable).
- **Properties:** 340px glass card (full-width phone): glyph/name/kind, Type, Location, Size/Contains, Modified, Trash original location, persistent **Show hidden files** switch (synced with `Ctrl+H` and `config.json`), Close.

## Wallpapers & Motion

| Wallpaper | Kind | Brightness | Side |
|---|---|---|---|
| Aurora (default) / Dusk / Snow | gradient | 0.84 / 0.86 / 0.90 | bright |
| Midnight / Ember | gradient | 0.12 / 0.10 | dim |
| Nebula | image (`wallpaper.png`) | 0.06 | dim |

- Gradients render once at output size; in software, colours are computed on a grid of at most 8 px and interpolated, with only the dither per pixel. A user's picture (any format `crystal-image` reads; an animation's first frame) decodes down to smallest whole factor covering output (≤16 MP); failures fall back to Aurora + notification.
- **Motion curve:** `cubic-bezier(0.2, 0.8, 0.2, 1)`. Disabled by `animations`, `--no-animations`, reduced motion, and Power saver. Zero looping/idle animations.

| Element | Motion | Duration |
|---|---|---|
| Popovers (Start, QS, centre) / Window open-close | fade + 8–10px slide / fade from 96% | 160ms |
| Banner & Level OSD in / out | drop/lift (or 8px rise) + fade | 280 / 220ms |
| Tiling relayout / Taskbar reorder / Switcher close | glide / slide / fly up | 200ms |
| Phone dock / Action sheet subpage & PushStack / Drawer | slide (drawer + scrim fade) | 220ms |
| Workspace switch / Action sheet | horizontal slide / rise (scrim 220ms) | 240 / 260ms |
| Hover (other than taskbar wave) | instant | — |

## Sessions, Backends, Display Features & Wayland

- **Backends (`crystal_comp::desktop::Backend`):** `drm` (real VT session, `auto` without `WAYLAND_DISPLAY`), `nested` (host Wayland dev window, `auto` with `WAYLAND_DISPLAY`), `headless` (deterministic software tests/goldens), `offscreen` (Vulkan GPU/dma-buf testing without VT). Siblings launch from compositor's directory on its inner display. `crystal-shell` is supervised with bounded exponential backoff; `crystal_shell_v1` is offered only over an inherited socket pair.
- **DRM/KMS:** Uses `/dev/dri/card*` + input (`crystal-greeter` root worker opens/revokes `/dev/input/event*` on VT switch, `linux_distro.md`, or `71-crystal-input.rules`). Prefers eDP/LVDS/DSI preferred mode; event-driven flips; `--idle-blank SECONDS` (default 300, `0` disables). Software DRM probes scan-out readback latency and draws directly into the mapped dumb buffer when fast (avoiding a shadow framebuffer), evaluates procedural wallpapers on demand into damage, and releases shadow/blur/glass caches while blanked, inactive, or lid-closed (`LIBINPUT_SWITCH_LID`). Runtime `libinput` (evdev+inotify fallback) with touchpad accel, 2-finger scroll, tap-to-click (1/2/3), clickfinger, disable-while-typing, lid & tablet-mode switches; `zwp_pointer_gestures_v1`, `wl_touch`, `zwp_tablet_manager_v2` (no pads); touch/pen falls back to pointer on non-supporting surfaces. Runtime `libxkbcommon.so.0` keymaps (`Super+Space` per-window switch). `Ctrl+Alt+F1..F12` switches VTs cleanly; exit/signals restore CRTC, gamma, text/keyboard mode.
- **Inner Wayland server:** Serves the public socket, all `wp_security_context_v1` sandbox listeners (≤30), and all connected Wayland clients (≤256, including shell, IME, AT-SPI, accessibility consumers, and capture) from one poll set on one thread (zero per-client threads, exact earliest deadline or `None` when idle).
- **Nested:** Persists size in `$XDG_STATE_HOME/crystal/nested-size`; socket `$XDG_RUNTIME_DIR/crystal-wayland-$PID`; `Ctrl+Alt+G` toggles host shortcut inhibit; `F11` fullscreen & `F12` `--debug-overlay` (FPS, frame time, damage, surface, focus, workspace, buffer age, protocol errors) are nested-only; `--trace-wayland=outer|inner|all` never logs payloads; `--capture` dumps inner output.
- **Colour, Night Light & HDR:** Night Light (5500 K–2000 K) via CRTC gamma using `/usr/share/zoneinfo/zone1970.tab` sunset/sunrise (0 frame cost). ICC v2/v4 (`~/.local/share/icc`, `/usr/share/color/icc`, `/var/lib/colord/icc`) loads `vcgt` under Night Light + primaries (no SDR gamut mapping). HDR (Vulkan + EDID ST 2084): BT.2100 PQ 10-bit (`HDR_OUTPUT_METADATA`, `Colorspace`, per-connector `max bpc`, `Broadcast RGB` Full when present, and bypassed `GAMMA_LUT`/`DEGAMMA_LUT`), half-float composition buffer (cleared on allocation, pure gamma 2.2 SDR EOTF so SDR shadows match SDR displays without piecewise-sRGB lift, tone-mapped in BT.2020, and HDR-aware Night Light via Bradford LMS chromatic adaptation in BT.2020), 203 cd/m² SDR white default, no direct scan-out; disconnecting an HDR display clears its KMS HDR state. Built-in procedural wallpapers (`Aurora`, `Midnight`, `Dusk`, `Ember`, `Snow`) render natively on Vulkan at physical output resolution in floating point (avoiding 8-bit PQ banding and multi-monitor upscaling) with Display-P3 wide gamut and subtle HDR core radiance on HDR outputs; `Nebula` adds edge-preserving dark-cloud debanding, Display-P3 teal richness, and HDR starlight highlights. HDR is per display: `hdr` for the main one, `hdr:<connector>` for others (Refract › Displays › Arrangement), one SDR white level for all; each display's own renderer composes and encodes, so an SDR screen beside an HDR one is unaffected. `wp_color_management_v1` (v1–3) describes each display through its own `wl_output` (including `target_max_cll`/`target_max_fall`), and a surface's preferred description is that of the display most of it is on (`preferred_changed`/`preferred_changed2` when it moves). On Vulkan, `wp_color_management_v1` offers parametric creators (`set_primaries`, `set_tf_power`, `set_luminances`, `set_mastering_display_primaries`, `extended_target_volume`), `windows_scrgb`, and `windows_bt2100` (v3); sRGB/ext-sRGB/`compound_power_2_4`/gamma 2.2/BT.1886/ext-linear/PQ/HLG/power transfers; sRGB/BT.2020/Display P3/DCI-P3/Adobe RGB primaries; and 10-bit (`AR30`/`XR30`/`AB30`/`XB30`) + half-float (`AB4H`/`XB4H`) dma-bufs; software offers sRGB/gamma 2.2 only; no ICC surface descriptions. On Vulkan, `frog_color_management_factory_v1` (v1) is also offered for Gamescope, mpv, Wine/Proton Wayland, and Mesa WSI clients, sending per-display `preferred_metadata` and accepting sRGB, gamma 2.2, ST 2084 PQ, and scRGB linear surfaces.
- **Magnifier & Colour filter:** Full-screen zoom around pointer or 480×300 Lens (≤half screen, 2px `accent` frame), works on lock screen; composes into extra buffer + last pass only when active (no direct scan-out). Machado et al. (2009) sRGB matrix + inversion uses CRTC `CTM` + gamma in SDR (0 frame cost, keeps direct scan-out), else last pass. Cursor enlarged/filtered; captures exclude both.
- **Fast mice (DRM):** A mouse reporting faster than ~330 Hz is read at most every 6 ms (the kernel queues the rest); slower mice, and any mouse while a client locks the pointer, are read at once.
- **Fullscreen games & video (DRM only, off in Power saver):** Direct scan-out for opaque fullscreen XRGB8888 sRGB non-transformed/non-y-inverted dma-bufs (explicit/implicit fence). `wp_tearing_control_v1` `async` skips vblank when nothing overlays (never for `video`). `wp_content_type_v1` picks highest refresh for `game`, lowest ≥2× multiple of 48-frame measured rate for `video` (no blanking mode switches only), preferred rate otherwise (`photo` unchanged).

### Wayland Protocols & Error Rules
- Client event queue holds up to 1 MiB (pointer motion coalesced) before disconnect. Errors send `wl_display.error` on the object (or related interface: `xdg_toplevel_session_v1.rename` → `xdg_session_v1`; toplevel-drag source used as selection → `xdg_toplevel_drag_manager_v1.invalid_source`), `invalid_object` for bad global/version, or `invalid_method` for unknown opcode, above-version request, wrong interface, missing fd, or Crystal limits. `wl_surface` rejects requests above bound version.
- **Intentional lenient checks:** `ack_configure` serials not matched; pre-configure buffer attach allowed; destroying parent with live children does not raise `defunct_*`; popups configured at `get_popup`; toplevel icons accept ARGB; syncobj buffers may commit without points; failed acquire-fence export ignored; dma-buf `create` accepted alongside `create_immed`; non-`wl_surface` interfaces accept requests above bound version.

| Group | Protocols (version) & Key Rules |
|---|---|
| Surfaces & windows | `wl_compositor` (7, all 8 `set_buffer_transform`, SHM copied on commit w/ `wl_buffer.release` before frame cb), `wl_subcompositor` (1), `wl_shm` (3), `wl_output` (4), `wl_fixes` (2, `destroy_registry` + `ack_global_remove` per registry), `wp_viewporter` (1), `wp_fractional_scale_manager_v1` (1), `wp_single_pixel_buffer_manager_v1` (1), `xdg_wm_base` (7), `zxdg_decoration_manager_v1` (2), `xdg_wm_dialog_v1` (1), `xdg_toplevel_drag_manager_v1` (1), `xdg_toplevel_icon_manager_v1` (1, 48px+16px), `xdg_toplevel_tag_manager_v1` (1, ≤256B), `xdg_activation_v1` (1), `zxdg_exporter`/`importer_v1`/`v2` (1, ≤32/app), `xdg_session_manager_v1` / `xx_session_manager_v1` (1), `zxdg_output_manager_v1` (3), `wp_alpha_modifier_v1` (1, content only, no scan-out), `xdg_system_bell_v1` (1, alert sound + optional 150ms `accent` screen flash ≤2/s, silent in DND) |
| Timing & buffers | `wp_presentation` (3, kernel vblank/flags on DRM), `wp_fifo_manager_v1` (1, ≤4 deep), `wp_commit_timing_manager_v1` (1, real timer), `zwp_linux_dmabuf_v1` (6, Vulkan single-plane, y-inverted flipped/no scan-out, interlaced weave, invalid flags fail), `wp_linux_drm_syncobj_manager_v1` (1), `wp_content_type_manager_v1` (1), `wp_tearing_control_manager_v1` (1) |
| Input | `wl_seat` (11), `wp_cursor_shape_manager_v1` (2), `zwp_pointer_gestures_v1` (3), `zwp_tablet_manager_v2` (2, no pads), `zwp_relative_pointer_manager_v1` (1), `zwp_pointer_constraints_v1` (1), `wp_pointer_warp_v1` (1), `zwp_input_timestamps_manager_v1` (1), `zwp_keyboard_shortcuts_inhibit_manager_v1` (1), `zwp_idle_inhibit_manager_v1` (1), `zwp_text_input_manager_v3` (2), `wl_data_device_manager` (4) & `zwp_primary_selection_device_manager_v1` (1, zero-copy `SCM_RIGHTS`, Ctrl forces copy) |
| Colour & effects | `wp_color_manager_v1` (3), `frog_color_management_factory_v1` (1, Vulkan only), `wp_color_representation_manager_v1` (1, premultiplied RGB), `ext_background_effect_manager_v1` (1, ≤64 blur rects else bbox) |
| Sandboxes & private | `wp_security_context_manager_v1` (non-sandboxed only, ≤30 sockets, ≤4/conn); public `crystal_theme_v1`, `crystal_glass_v1`, `crystal_scroll_v1`, `crystal_a11y_provider_v1`; non-sandboxed `crystal_capture_launcher_v1`, `crystal_agent_launcher_v1`; private `crystal_shell_v1` (shell), `crystal_capture_v1` (`crystal-capture`), `zwp_input_method_manager_v2` & `zwp_virtual_keyboard_manager_v1` (`crystal-ime`), `crystal_a11y_consumer_v1` (a11y consumers), `crystal_a11y_bridge_v1` (`crystal-atspi`) |
| Not offered | `ext_session_lock_v1`, `ext_idle_notify_v1`, `ext_foreign_toplevel_list_v1`, `ext_data_control_v1`, `zwp_xwayland_keyboard_grab_manager_v1`, `wp_drm_lease_device_v1`, third-party capture |

- **X11 apps:** On-demand `xwayland-satellite` on `DISPLAY` (Refract › Desktop & Windows › X11 apps); windows arrive as standard `xdg_toplevel`s. Without a client for about a minute it is stopped (~40 MB); the next client restarts it.

## Efficiency Budget

Verified by `crystal-acceptance` (10s idle wakeups & memory with all apps open; drag damage).

### CPU, Wakeups & Rendering

| State | Target |
|---|---|
| Idle desktop | 0 wakeups/s in compositor and shell |
| Clock / Banner / Level OSD | 1/min on the minute / 1 deadline timer / 1 deadline timer |
| Notification centre open / Pointer move | Redraw on change only / cursor plane only (no frame) |
| Window drag (60 Hz, 1080p) | Damage limited to old + new window rects |
| Frame-paced SHM client | ≤24 frames/s, 1 wakeup/frame (`wl_buffer.release` paired with frame callback) |
| Power saver | Blur off, motion off, 30 Hz cap |

- **Vulkan (DRM default):** Composes directly into two tiled scan-out images with buffer age; partial SHM row uploads; ¼-res GPU live blur; cached software title/icon/text textures; <1ms CPU record; GPU completion fence polled, never blocked. Imports single-plane `zwp_linux_dmabuf_v1` buffers once and waits on client fences.
- **Software (fallback & goldens):** Deterministic reference (`crystal-comp/src/paint.rs`); runtime Vulkan error falls back seamlessly. Blending, interpolation, and blur use the vector instructions the build targets (`crystal_sys::simd`: AVX2, SSSE3, or SSE2 on x86-64; NEON planned), chosen when compiling, never at run time. Every other CPU, and the ends of rows, use plain loops written so the compiler vectorizes them (no library calls or saturating float casts inside), with the same pixels. Damage is split so hidden pixels are not drawn, and copied to write-combined scan-out memory once. Forced via Refract › Displays › Rendering, `--renderer`, or `~/.local/state/crystal/renderer`.
- **1080p reference timings (i7-1255U Iris Xe, blur 28):** Drag over wallpaper 12.7ms SW / 3.0ms GPU (0.4ms CPU); Drag live blur 37.9ms SW / 4.9ms GPU (0.7ms CPU); Stacked glass pointer 28.1ms SW / 3.8ms GPU (0.4ms CPU); Accent redraw 14.8ms SW / 2.4ms GPU (0.4ms CPU); Terminal scroll 11.6ms SW / 3.6ms GPU (2.0ms CPU).
- **1080p software compose times (i7-1255U, one core, x86-64-v3 / baseline SSE2 build):** Drag glass over wallpaper 0.9 / 1.5 ms; Drag glass over glass 2.7 / 4.0 ms; Drag opaque over opaque 0.7 / 0.8 ms; Glass window content change 0.7 / 1.2 ms; Taskbar change 0.3 / 0.5 ms; Whole built-in wallpaper 3.3 / 4.3 ms.

### Memory (Release Builds)

Compositor + shell + notification daemon (all buffers/caches/scanout; excludes apps):

```
ceiling = 64 MB + 64 MB × (total screen pixels ÷ 1920×1080)
```

| Item (1080p SDR) | Scale | Size | Config | Estimate | Ceiling |
|---|---|---|---|---|---|
| `crystal-comp` + `crystal-shell` | fixed | 7 + 5 MB | 1 × 720p | 34 MB | 92 MB |
| Glyph + icon + notif caches | fixed | 0.5 + 0.25 + 0.1 MB | **1 × 1080p** | **53 MB** | **128 MB** |
| Scanout (2×) + shadow FB (SW) | pixels | 16.6 + 8.3 MB | 2 × 1080p (planned) | 91 MB | 192 MB |
| Wallpaper + ¼-res glass cache | pixels | 8.3 + 0.5 MB | 1 × 1440p | 82 MB | 178 MB |
| Shell surfaces (taskbar + 1 panel, 2×) | pixels | 4.3 MB | Phone 1170×2532 | 95 MB | 155 MB |
| HDR comp buffer (half-float, when on) | pixels | (16.6 MB / 66 MB 4K) | 1 × 4K / 2 × 4K | 167 / 319 MB | 320 / 576 MB |

- **Per-app budgets (resident memory excluding shared window buffers, enforced on release builds only; debug builds report only):** Onyx 12 MB · Lattice 16 MB · Refract 12 MB · Beryl 10 MB · Opal 20 MB.
