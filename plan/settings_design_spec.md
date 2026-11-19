# Refract (Settings) — UI Design Specification

Refract configures the desktop. Its layout copies macOS System Settings:
a sidebar of coloured categories on the left, and inset grouped rows on the
right. It uses the window frame, glass, and tokens in `ui_design_spec.md`.

## Sidebar (220px)

The sidebar sits on the full window glass with no fill of its own. A 1px
`edge` line separates it from the content. From top to bottom:

1. **Search:** a 30px field with an 8px radius, a `hover` fill, and a
   magnifier. Typing filters the categories by name and keywords
   ("tiling" finds Desktop & Windows, "dark" finds Appearance and Wallpaper). Enter opens
   the first match.
2. **Account card:** a 34px avatar, the user's name, and "Local account"
   in `text 2`.
3. **Categories,** in groups separated by 10px:

| Group | Category | Icon |
|---|---|---|
| Connect | Wi-Fi | wifi, blue |
| Connect | Bluetooth | bluetooth, blue |
| Connect | Network | globe, jade |
| Alerts | Notifications | bell, red |
| Alerts | Sound | speaker, rose |
| Look | Appearance | half-filled circle, `text` |
| Look | Desktop & Windows | columns, `text` |
| Look | Wallpaper | picture, cyan |
| Look | Displays | monitor, blue |
| Look | Accessibility | universal access, blue |
| Power | Battery | battery, green |
| Power | Storage | hard drive, `text 2` |
| Input | Keyboard | keyboard, `text 2` |
| Input | Mouse & Touchpad | mouse, `text 2` |
| People | Users & Accounts | two people, violet |
| People | Privacy & Security | shield, blue |
| System | Date & Time | clock, `text 2` |
| System | Language & Region | language, blue |
| System | Default Apps | grid, `text 2` |
| System | Software Update | arrows, `text 2` |
| System | About | info, `text 2` |

The sidebar scrolls when it is taller than the window.

Each category is a 30px row with a 15px Font Awesome glyph in the
category's colour, with no tile behind it (see Icons in `ui_design_spec.md`),
and its name.
Hover uses `hover`. The selected category is filled with `accent`, and its
text and glyph turn `on accent`.

## Content

- **Toolbar** (44px, no divider): back and forward buttons (28px, disabled
  when there is no history), then the page title, 15px semibold. Back and
  forward step through the categories visited in this window.
- **Body:** a bubble layout. The whitespace is `window page` (55–60%
  frosted). The page content is centered in a column at most 640px wide,
  with 24px side padding.
- **Groups:** each group is a `window panel` bubble with a 14px radius and a
  1px `edge` ring. Groups are 18px apart.
- **Rows:** 44px high with 9px × 14px padding. The label is regular weight
  on the left. The control or value is on the right: a switch, a select, a
  button, or a value in `text 2`. Rows inside a group are divided by 1px
  `edge` lines. A row that holds a large control (preview cards, layout
  cards, wallpaper thumbnails) puts its label above the control.
- **Footnotes:** explanations go under a group as a footnote, as on macOS:
  11.5px `text 2`, 6px from the bubble's left edge, at most 64 characters
  wide. Rows carry a second line only when it states a value.
- **Heroes:** some pages open with a large item above the first group (the
  current wallpaper, the battery level, or the Crystal logo).

## Pages

Every page follows the content rules above. Footnotes explain behavior,
and where it matters, how the setting saves energy.

### Wi-Fi
- **Wi-Fi** switch (shared with Quick Settings), then the current network:
  name, "Connected · Wi-Fi 6 · Secured", and a check.
- **Networks** in range: signal bars (four steps), name, "Saved" or band,
  and a lock for secured networks. Clicking one joins it. Then **Other
  network…** with a Join button.
- **Ask to join new networks** (switch) and **Known networks** (count).
- Footnote: Crystal scans only while this page or Quick Settings is open,
  never in the background.

### Bluetooth
- **Bluetooth** switch (shared with Quick Settings). Footnote: visible as
  "crystal" while this page is open.
- **Devices:** a round glyph (headphones, keyboard, mouse), name, kind, and
  "Connected · battery 72%" or "Not connected". Clicking a device connects
  or disconnects it.

### Network
- **Airplane mode** (turns Wi-Fi and Bluetooth off together), **Ethernet**
  status, **VPN** switch per profile.
- **Metered connection** ("Pauses updates and background syncing"), **Host
  name**, **IP address**.

### Notifications
- **Do not disturb**, **Turn on automatically** (with the schedule as its
  second line), **Show previews** (Always, When unlocked, Never), **Banner
  time** (3, 5, or 8 seconds).
- **Per app:** one row per app with its glyph and an Allow switch.
  Footnote: notifications from apps that are off are dropped without
  waking the shell. The banner time is `banner_seconds` and the apps that
  are off are `muted_apps` in `config.json`.
- **Grouping** (by app), **History** (50 newest), **Test notification**.

### Sound
- **Output volume** slider (shared with Quick Settings), **Mute**,
  **Output** device. Footnote: the mixer runs only while something plays.
- **Input** device and **Input volume** slider.
- **Alert sound** (Crystal, Chime, Pop, None), **Play feedback when volume
  changes**, **Mono audio**.

### Appearance
- **Appearance:** "Adaptive". **Wallpaper brightness** gauge with the
  45–55% switch band and its result.
- **Accent colour** swatches. **Frosted glass** and **Motion** switches.

### Desktop & Windows
- **Window layout:** Tiling / Floating cards, then **Workspaces**, **Gaps**,
  **Snap to screen edges**. On phones: "Window layout: Full screen" and
  "Workspaces: Off on phones" only.
- **Desktop icon snapping** switch.

### Wallpaper
- Hero with the current wallpaper and its resulting look, then six
  thumbnails (Aurora, Midnight, Dusk, Ember, Snow, Nebula).

### Displays
- **Brightness** slider (shared with Quick Settings), **Night light** with
  **Warmth** and **Schedule** (Sunset to sunrise, custom, manual) when on.
- **Resolution**, **Scale**, **Refresh rate** (60 or 120 Hz), **Turn off
  screen**. Footnote: Crystal draws only when something changes, so a high
  refresh rate costs energy only while things move.
- **Screens** (v3), **Scanout memory**, **Memory ceiling**.

### Accessibility
- **Text size** (Default, Large, Larger), **Bold text**, **Increase
  contrast**.
- **Reduce transparency** (turns frosted glass off) and **Reduce motion**
  (turns animations off). Both are the inverse of the Appearance switches
  and also save energy.
- **Pointer size**, **Sticky keys**, **Screen reader**.

### Battery
- Hero: battery glyph, percentage, time left.
- **Power saver** and **Turn on power saver at** (10, 15, 20%, Never).
- **Battery health** and **Limit charging to 80%**.
- **Usage by app** over 24 hours: glyph, name, a usage bar, and a
  percentage. "Crystal desktop" is listed too, with the Crystal logo.
- **Wakeups when idle** and **Clock**.

### Storage
- Hero: used and free space with a segmented bar (Apps, Documents,
  Pictures, System), then one row per category with a color dot and size.
- **Trash** (item count, Empty) and **Temporary files** (size, Clean).

### Keyboard
- **Layout**, **Key repeat rate**, **Delay until repeat**.
- **Caps Lock key** (Caps Lock, Escape, Control) and **Right Alt acts as
  Super**.
- A few window shortcuts and **All shortcuts** (opens the shortcut sheet).

### Mouse & Touchpad
- **Pointer speed**, **Natural scrolling**.
- **Tap to click**, **Two-finger click for menus**, **Three-finger swipe
  between workspaces**.

### Users & Accounts
- Hero: avatar, name, role. **Password** (Change…), **Log in
  automatically**.
- **Guest user** (wiped at log out) and **Other users** (Add user…).

### Privacy & Security
- **Screen lock** delay, **Require password after sleep**, **Firewall**,
  **Disk encryption**.
- **Location services**, **Camera**, and **Microphone**, each listing which
  apps have asked. Footnote: apps must ask first.
- **Share diagnostics** (off). Footnote: Crystal sends nothing unless you
  turn this on.

### Date & Time
- **Set time automatically**, **Time zone**, **24-hour time** (changes the
  taskbar clock at once), **First day of week**.
- Footnote: the clock never shows seconds, because that would wake the
  processor every second.

### Language & Region
- **Language**, **Region**, **Formats** (a live example of numbers and
  dates), **Check spelling**.

### Default Apps
- **Terminal**, **Files**, **Text editor**, **Web browser**, each with its
  glyph and a select of installed apps that can handle it.

### Software Update
- Hero: update glyph, "Crystal 0.1.1 is ready", size. **Restart now** and
  **Last checked**.
- **Automatic updates** and **Download on metered connections**. Footnote:
  Crystal checks once a day, batched with other network work, so the radio
  wakes once.

### About
- Hero: the Crystal logo, name, version. **System**, **Display**, **Memory**,
  **Licence**, **Icons** (Font Awesome Free attribution), then the memory
  budget table.

## Phone

On phone screens Refract copies iOS Settings: a list page that pushes
detail pages.

- **List page:** a 32px bold "Settings" large title, then a 36px search
  field, then the account card (48px avatar, name, "Local account") in its
  own bubble. The categories follow in the same groups as the desktop
  sidebar, one bubble per group. Each row is 46px high, with the category
  glyph (17px, in its colour), the name at 15px, and a chevron in `text 3`.
  Search filters the rows.
- **Detail page:** a 44px bar with an accent "‹ Settings" back button on
  the left and the page title centered (16px semibold). The page content
  is the same as on the desktop, with 16px side padding. Grids drop to two
  columns.
- Tapping a row pushes its page. Back returns to the list. Opening Refract
  from elsewhere (Quick Settings, a notification) goes straight to the
  detail page it asked for.
- Desktop back/forward history is not used on phones.

## Behavior

Every control applies at once. There is no Apply button. Settings write to
the Crystal config file, and running shells pick up changes through
inotify. Other surfaces that change the same setting stay in sync: Wi-Fi,
Bluetooth, volume, brightness, Do not disturb, and Power saver with Quick
Settings, and the window layout with the taskbar button.

## Native backend coverage

The web demo uses representative data to show each layout. In a native session,
Refract displays data from available services and marks missing values as
unavailable. Telemetry such as app battery use, per-category storage, permission
history, and update progress has no native provider yet.

Wi-Fi requests a scan from the open page and joins saved supplicant profiles.
Creating profiles and entering credentials are still pending. The Bluetooth
page uses the adapter's existing name and scopes BlueZ discovery to its bus
connection. Output volume, mute, and backlight can be applied live. Input
audio and device selection need additional mixer support.

Layout changes travel through the watched configuration to the trusted shell,
which sends the compositor's layout request. The native wallpaper file
control accepts a PNG path. Built-in thumbnails use the matching wallpaper's
adaptive text colour. Custom wallpaper thumbnails and a graphical file
chooser are pending.

Preferences with no native consumer are saved for later use. Account
administration, storage cleanup, and update actions need their respective
services. The clock display uses the system's local time and the configured
12- or 24-hour format. Changing the host time zone or time-sync service is
outside the current backend.
