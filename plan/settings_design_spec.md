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
| Input | Printers & Scanners | printer, `text 2` |
| People | Users & Accounts | two people, violet |
| People | Privacy & Security | shield, blue |
| System | Date & Time | clock, `text 2` |
| System | Language & Region | language, blue |
| System | Default Apps | grid, `text 2` |
| System | Software Update | arrows, `text 2` |
| System | About | info, `text 2` |

The sidebar scrolls when it is taller than the window.

Startup apps are not a category here. They are turned on and off on the
Startup apps page of Quartz (`crystal-quartz`), which lists the compositor and
shell as required, with no switch.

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
  and a lock for secured networks. Clicking one joins it: a password
  dialog for WPA2/WPA3 personal, a sign-in form (user name, password, the
  server domain, PEAP or TTLS, and a **Don't check the server** switch) for
  WPA-Enterprise. The server's certificate must chain to a system CA and
  match the domain. With no domain the form does not join until the switch
  is on; then the message warns that a nearby access point with the same
  name could capture the sign-in. Then **Other network…** with a Join button: the
  name and its security (WPA2, WPA3, Enterprise, None), then the password
  or sign-in.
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
  status, **Connection**.
- **Metered connection** ("Pauses updates and background syncing"), **Host
  name**, **IP address**.
- **VPN:** one row per saved VPN (shield glyph, name, "Connected",
  "Connecting…", the reason it stopped, or its protocol), with **Remove**
  and a switch. **Add VPN…** imports a WireGuard `.conf`, OpenVPN `.ovpn`,
  or Cisco `.pcf` file. A plugin VPN that stops for want of a user name and
  password asks for them ("Sign in to “Work”") and keeps them in its
  profile. Footnote: OpenVPN and others need their NetworkManager plugin;
  Quick Settings switches the VPN used last.
- **Hotspot:** a switch, then **Network name**, **Password** (shown, with
  **Change…**), and while it runs a QR code to join ("Point a phone's
  camera at the code to join."). The first time it is named after the
  computer with a random twelve-character password. Footnote: shares the
  wired or mobile connection; Wi-Fi leaves its network while it runs. It
  does not start while Wi-Fi is off or carries this computer's internet
  (also under a tunnel), or while there is no internet (it would have
  nothing to share); the footnote says why. It stops by itself when the
  connection it shares goes away. A failed start or change is named under
  the rows.
- **Proxy:** Off, Manual, or Automatic. Manual: **Web proxy**, **Secure
  web proxy** ("Same as web" when empty), **SOCKS proxy**, and **Bypass
  for** (default `localhost,127.0.0.0/8,::1`), each with **Edit…**.
  Automatic: **Configuration URL** (a PAC file; empty finds one with WPAD).
  Footnote: apps opened from now on use it, and so does the ProxyResolver
  portal.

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
  **Balance** (outputs with a left and a right channel; the label reads
  "Centre", "20% left"), **Output** device. Footnote: the audio server keeps
  the device choice.
- **Input** device, **Input volume** slider, **Mute microphone**, and
  **Input level** with a **Test** button that runs a level meter until
  Stop. Footnote: muted, the apps using the microphone, or none.
- **Apps:** one volume slider per app that is playing (at most 8), or
  "Nothing is playing".
- **Profiles:** one choice per sound card with more than one available
  profile (at most 4).
- **Alert sound** (Crystal, Chime, Pop, None), **Play feedback when volume
  changes**, **Mono audio**.

### Appearance
- **Appearance:** "Adaptive". **Wallpaper brightness** gauge with the
  45–55% switch band and its result.
- **Accent colour** swatches. **Frosted glass** and **Motion** switches.

### Desktop & Windows
- **Window layout:** Tiling / Floating cards, then **Workspaces**, **Gaps**,
  **Snap to screen edges** (halves, quarters, and snap layouts on maximize
  hover), **Jelly windows** (`jelly_windows`, off by default; elastic spring
  deformation when moving windows, disabled by `animations = false` and Power
  saver), **Restore windows after logout** (`session_restore`), and
  **Desktop icon snapping**. On phones: "Window layout: Full screen" and
  "Workspaces: Off on phones" only.
- **Hot corners:** Top-left, Top-right, Bottom-left, Bottom-right action
  pickers (Off, Overview, Start menu, Quick Settings, Notification centre,
  Show desktop, Lock screen).
- **Window rules:** list of rules matched on `app_id` and/or
  `xdg_toplevel_tag_v1` (workspace, floating/tiled, always-on-top, PiP,
  opacity) with Add… and Remove controls.
- **X11 apps** (`xwayland`, on by default; Linux only, absent on LunaOS):
  whether the session offers an X11 display. Crystal holds the sockets and
  starts `xwayland-satellite` only when the first X11 client connects.
  Applies at the next sign-in (apps keep the `DISPLAY` they started with);
  `--no-xwayland` overrides it.

### Wallpaper
- Hero with the currently active wallpaper (scheduled or default) and its resulting look, then six
  thumbnails (Aurora, Midnight, Dusk, Ember, Snow, Nebula) and a Browse… file picker for the default wallpaper.
- **Scheduled wallpapers:** master switch, list of time-based rules (seasons, holidays, custom date ranges,
  and time-of-day windows) each with its own wallpaper picker, enable switch, and remove button — plus a
  duration selector on holiday rules (Day only, That week, That month, or Month until day after) — and
  actions to add a holiday/season, custom date range, custom time of day, or auto-match pictures (PNG,
  JPEG, BMP) from the Pictures folder. Footnote: holidays and custom dates override seasons, time-of-day rules take priority
  over dates, and evaluation runs on the shell's existing minute clock with no extra wakeups.

### Displays
- **Brightness** slider (shared with Quick Settings), **Night light** with
  **Warmth** and **Schedule** (Sunset to sunrise, Custom, Manual) when on.
  Custom adds **From** and **To**; Sunset to sunrise shows today's times
  from the time zone's coordinates. Footnote: the display applies it, so it
  costs nothing while the screen is still.
- **HDR** switch, shown when the display's EDID accepts HDR10, and
  **SDR content brightness** (120, 160, 203, 250, 300 cd/m²) when on.
  **Color profile** lists installed ICC profiles and None (sRGB). Footnote:
  the display's name; HDR needs the Automatic renderer and switches
  immediately.
- **Resolution**, **Scale**, **Refresh rate** (60 or 120 Hz), **Turn off
  screen**. Footnote: Crystal draws only when something changes, so a high
  refresh rate costs energy only while things move.
- **Rendering** (Automatic, Software), stored as the `renderer` preference
  and read by the compositor when the session starts. Automatic composes
  with Vulkan when the GPU supports it. Software composes on the CPU and
  offers no GPU buffers, so the whole desktop renders in software: Crystal
  apps draw into SHM and GL apps get `LIBGL_ALWAYS_SOFTWARE=1`. Footnote:
  applies the next time you sign in.
- **Screens** (one until multiple screens arrive), **Scanout memory**,
  **Memory ceiling**.

### Accessibility
- **Text size** (Default, Large, Larger, Largest, Double: 100, 115, 130,
  160, and 200%; the taskbar and phone status strip, fixed-height bars,
  stop at 130% as Windows' taskbar does, and the magnifier enlarges them
  further; above 130% Start's grid and Quick Settings' tiles take fewer
  columns), **Bold text**, **Increase contrast** (solid surfaces,
  Onyx included, stronger secondary text and edges; also sent to other apps
  through the Settings portal).
- **Magnifier** (Off, Full screen, Lens), **Magnification** (1.5×, 2×, 3×,
  4×, 6×, 8×), and **Colour filter** (Off, Greyscale, Inverted, Greyscale
  inverted, and corrections for red-, green-, and blue-weak sight). Super+=
  and Super+- step the magnification for the session. See
  `ui_design_spec.md`, "Magnifier and colour filter".
- **Reduce transparency** (turns frosted glass off) and **Reduce motion**
  (turns animations off). Both are the inverse of the Appearance switches
  and also save energy.
- **Text size** and **Pointer size** also reach other apps
  (`ui_design_spec.md`, "Other apps' look").
- **Pointer size**, **Flash the screen for alerts** (the visual bell).
- **Screen reader** (`accessibility.screen_reader`): spawns
  `crystal-reader`. Super+Ctrl+Enter flips the same switch anywhere. The
  footnote lists the Super+Alt commands (`accessibility_agent_spec.md`,
  "Screen reader"). Below it: **Speaking rate** (`reader_rate`: Normal,
  Slowest, Slow, Fast, Fastest), **Voice** (`reader_voice`: Default,
  Female, Male), and **Typing echo** (`reader_echo`: Characters, Words,
  Characters and words, Off). They apply at once.
- **Sticky keys** (a tapped Shift, Ctrl, Alt, or Super holds for the next
  key or click; a second tap locks Shift, Ctrl, and left Alt until a
  third; Super and Right Alt release on the second tap, so Start stays
  reachable), **Slow keys** and **Bounce keys** (Off, 0.2, 0.5, 1, or 1.5
  seconds).
- **Mouse keys** (the number pad while Num Lock is off: directions move
  with acceleration, 5 clicks, + double-clicks, 0 holds, . lets go, and
  /, *, and - choose the left, middle, or right button) and **Click by
  resting the pointer** (dwell click: Off, 0.5, 1, 1.5, or 2 seconds; a
  left click once the pointer rests after a move; never while a button is
  held).
- The keyboard and mouse aids run in the DRM backend before XKB, so apps,
  Crystal's shortcuts, and the lock screen all follow them. They use a timer
  only while a key is held or a dwell is pending. A nested session follows
  its host.

### Battery
- Hero: battery glyph, percentage, time left.
- **Power saver** and **Turn on power saver at** (10, 15, 20%, Never).
- **Battery health** and **Limit charging to 80%**.
- **Usage by app** over 24 hours: glyph, name, a usage bar, and a
  percentage. "Crystal desktop" is listed too, with the Crystal logo.
- **Wakeups when idle** and **Clock**.
- **Power mode** (power-profiles-daemon or TuneD, when installed). Power
  saver switches it to the saving mode and back.
- **Lid closed on battery** and **Lid closed when plugged in** (Sleep,
  Sleep then hibernate, Hibernate, Lock the screen, Shut down, Do nothing;
  only what the machine can do), and **Hibernate after** (30 minutes to 3
  hours) while Sleep then hibernate is chosen. They write logind and
  sleep drop-ins through Crystal's root helper (`crystal-admin`), and
  Polkit asks for an administrator.

### Storage
- Hero: used and free space with a segmented bar (Apps, Documents,
  Pictures, System), then one row per category with a color dot and size.
- **Trash** (item count, Empty) and **Temporary files** (size, Clean).

### Keyboard
- **Layout**, **Key repeat rate**, **Delay until repeat**.
- **Caps Lock key** (Caps Lock, Escape, Control) and **Right Alt acts as
  Super** (`right_alt_super`: Automatic, Always, Never). Automatic, the
  default, makes it Super only when no configured layout uses Right Alt as
  AltGr (Level 3 or 5), so UK, German, Polish and other typists keep `€`,
  `ł`, `ą` and the rest.
- **Input method** (`input_method`: Automatic, Fcitx5, IBus, None), **In
  use** (the engine Automatic found, or none installed: only emoji and
  symbols), and **Languages and engines: Open…**, which starts the
  engine's own settings (`fcitx5-configtool`, `ibus-setup`) when
  installed.
- **Keyboard shortcuts editor:** all compositor actions grouped by category
  (Desktop & Shell, Applications, Windows) with per-action Edit… dialogs,
  live conflict detection (highlighting colliding actions and offering
  Replace), `"off"` / `"default"` support, and **Reset all shortcuts**.

### Mouse & Touchpad
- **Pointer speed**, **Natural scrolling**.
- **Double-click speed** (`double_click`: the longest gap between the two
  clicks, 1000 down to 200 ms, 600 ms by default; the value is shown below
  the slider). Every Crystal app applies it at once.
- **Tap to click**, **Two-finger click for menus**, **Three-finger swipe
  between workspaces**.

### Users & Accounts
- Hero: avatar (the account picture, else the initial), name, role
  (Administrator or Standard account).
- **Picture** (Change…, a PNG, also shown on the login screen),
  **Password** (Change…: current, new, and again), **Log in
  automatically** (needs Crystal's login manager).
- **Other users**: each with its picture, name, role and user name,
  Password…, Make admin/Make standard, and a remove button; then Add
  user… (full name, user name, password twice, Administrator). Footnote:
  changing other accounts asks for an administrator password, and a
  removed account's files stay. Account changes run `crystal-admin`
  through pkexec; the shell's Polkit agent asks, never Refract.
- **Fingerprint** (only with a reader, from fprintd): the reader's name and
  the fingers added, **Add finger…** (enrols the next free finger; the row
  shows "Touch the reader (2 of 5)" and Cancel while it runs) and
  **Remove all**. Footnote: fingerprints log in, unlock the screen, and
  approve administrator prompts; the password always works too.

### Privacy & Security
- **Screen lock** delay, **Require password after sleep**, **Firewall**,
  **Disk encryption** (On · LUKS2, Off) for the system, home, and swap
  volumes, and **Disk password** (Change…: the current disk password, the
  new one twice; Polkit asks for an administrator).
- **Thunderbolt devices** (only when boltd knows one): each device's name
  and state (Waiting for your approval, Allowed · connected, …) with
  **Allow** (enrols it, so it works whenever plugged in) or **Forget**.
  The shell posts a notification when a device waits; clicking it opens
  this page.
- **Location services**, **Camera**, and **Microphone**, each listing which
  apps have asked, with a switch to allow or deny and Forget (ask again).
  Footnote: apps must ask first. The shell is GeoClue's agent: with
  Location services off no app gets the location; an app (Flatpak or not)
  that asks for the first time is refused, listed here, and announced in a
  notification.
- **Search files in Start** (File names, Names and contents, Off).
- **Share diagnostics** (off). Footnote: Crystal sends nothing unless you
  turn this on.

### Date & Time
- **Set time automatically**, **Set time zone automatically** (needs
  Location services: the shell asks GeoClue once per network change and
  picks the nearest tz database zone; the fix, rounded to 0.1°, also
  drives Night Light's sunset schedule), **Time zone** (hidden while
  automatic), **24-hour time** (changes the taskbar clock at once),
  **First day of week**.
- Footnote: the clock never shows seconds, because that would wake the
  processor every second.

### Language & Region
- **Language**, **Region**, **Formats** (a live example of numbers and
  dates), **Check spelling**.

### Default Apps
- **Terminal**, **Files**, **Text editor**, **Web browser**, each with its
  glyph and a select of installed apps that can handle it.
- **Images**, **PDF documents**, **Video**, **Music**, **Mail**,
  **Calendar**, and **Calculator**: a select of installed apps, or Get
  *App* for Crystal's recommendation from Flathub (Loupe, Papers, Showtime,
  Decibels, Thunderbird, GNOME Calendar, GNOME Calculator), installed for
  this user and made the default. Defaults go to `mimeapps.list`. Choosing
  an app sets only the role's types its desktop file lists: Opal (installed
  with Crystal) takes PNG, JPEG, BMP, WebP, JPEG XL, and SVG, and GIF,
  HEIF, AVIF, and TIFF keep their own app.

### Printers & Scanners
- **Printers** from CUPS: name, state (Ready, Printing, Paused), Default,
  model; Make default, Test page, Pause/Resume, and remove. Refresh and
  **Add printer…** (printers CUPS finds on the network and USB, or an
  address), set up driverless (IPP Everywhere). Changes CUPS will not take
  from your account go through cups-pk-helper, so the shell's Polkit agent
  asks; Refract never sends a password.
- **Print queue**: each waiting document with Cancel. While the page is
  open, an IPP subscription with CUPS's D-Bus notifier keeps printers and
  the queue current as documents print; nothing is polled.
- **Scanners** (SANE) with Scan, saved to Pictures as PNG.

### Software Update
- Hero: update glyph, "Crystal 0.7.1 is ready", size. **Restart now** and
  **Last checked**.
- **Updates:** count, **Update now** (everything: system packages through
  the root helper, AUR in Onyx, Flatpaks through `flatpak`, which asks Polkit
  itself for system-wide apps), **Terminal**, and the pending list, each row
  "current → new" and its source. A Flatpak row also has **Update**: a
  Flatpak is updated on its own like any package, while native packages
  only update as a whole system.
- **Installed packages**, with a search field (name or package/Flatpak ID;
  Escape clears it, a second Escape leaves it) and a filter by source:
  explicitly installed native packages and Flatpak apps, each with
  **Uninstall**. A Flatpak row names its
  installation (user or system). Uninstalling a Flatpak also removes the
  runtimes only it used (as `pacman -Rs` does); its data in `~/.var/app`
  stays. Bazaar is needed only to find and install apps.
- **Firmware** (only when fwupd has updatable devices): each device with a
  newer release, "current → new", and **Update** (fwupdmgr downloads it;
  fwupd asks Polkit). Check now also refreshes fwupd's metadata.
- **Automatic updates** and **Download on metered connections**. Footnote:
  Crystal checks once a day, batched with other network work, so the radio
  wakes once.
- **Image-based systems** (Crystal Linux; rpm-ostree systems such as Fedora
  Atomic desktops): the system's packages are one read-only image. The
  installed list shows the packages the image is built with, without
  Uninstall. Crystal Linux finds updates by comparing the image's package
  list (`/usr/lib/crystal-linux/packages`) with Arch's repository
  databases, downloaded into `~/.cache/crystal/image-repos` and read with
  `pacman -Sl` (no root); rpm-ostree with `rpm-ostree upgrade --check`.
  **Update now** builds and installs the next image (`crystal-update`, or
  `rpm-ostree upgrade`). Once one is installed, the hero says "Crystal Linux
  261227.1200 is ready" with **Restart now**, and updates are counted
  against that image (`/var/lib/crystal-linux/staged`).

### About
- Hero: the Crystal logo, name, version, and operating system name.
- **Hardware:** **Hardware model** (DMI), **Motherboard** (when distinct),
  **Firmware** (BIOS/UEFI vendor, version, date, and boot mode), **Processor**
  (model, physical cores / logical threads, max frequency), **Memory** (total
  and used RAM), **Swap** (when configured), **Graphics** (each DRM GPU with
  resolved PCI name, driver, and VRAM), **Display** (each connected DRM
  display with EDID name and native resolution), and **Storage** (physical
  block devices with model and capacity, falling back to the root volume).
  Read on demand on a background thread when the page opens and dropped when
  leaving, with zero idle wakeups.
- **System:** **Device name**, **Operating system** (`/etc/os-release`),
  **Architecture**, **Kernel**, **Desktop** (Crystal version, Wayland, and
  renderer mode), **Uptime**, and **System report** (**Refresh** and **Copy
  system info** to clipboard).
- **Licence** and **Icons** (Font Awesome Free attribution).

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

Refract shows live data from the services that are available and marks
missing values as unavailable. Telemetry such as app battery use, permission history, and update
progress has no native provider yet.

Wi-Fi talks to NetworkManager over the system bus: it switches the radio
(lifting a soft rfkill block first), requests a scan when the page opens, lists
networks with signal strength and security, joins saved, secured (through
`crystal-ui`'s masked password prompt), or hidden networks, and disconnects or
forgets them. Bluetooth talks to BlueZ over the system bus: it switches adapter
power (lifting a soft rfkill block first), enables discovery and discoverability
only while the page is open, pairs (with a `KeyboardDisplay` `org.bluez.Agent1`
for passkey confirmation, PIN/passkey entry, display, and authorization),
trusts, connects, disconnects, and removes devices. Quick Settings and the tray
subscribe only to NetworkManager's manager object and BlueZ's adapter so they
stay in sync with Refract without waking on access-point or device chatter.

Network exposes live Airplane mode (rfkill), Ethernet link state, primary
connection, host name, and IP address (netlink). VPNs and the hotspot are
NetworkManager profiles: the page lists `vpn` and `wireguard` profiles and
the `802-11-wireless` profile in `ap` mode named `Hotspot` (others are left
alone), follows active connections'
`StateChanged`, and brings them up and down with `ActivateConnection` and
`DeactivateConnection`. Files are imported with `nmcli connection import`
(NetworkManager has no D-Bus call for it; each plugin parses its own
format) on a short-lived thread. A plugin VPN that fails with
`NO_SECRETS` or `LOGIN_FAILED` gets the user name and password written into
`vpn.data`/`vpn.secrets` with `password-flags` 0 through `Update`, next to
the secrets it already had (`GetSecrets`). Changing the hotspot likewise
reads the profile with `GetSettings` and changes only its name and
security; a running hotspot restarts once `Update` succeeds. No hotspot
profile is made before all saved profiles are read or while one is being
made. The shell (not Refract) sends `DeactivateConnection` for the hotspot
once its uplink is gone, so NetworkManager can rejoin Wi-Fi. The
hotspot profile (`Hotspot`) is WPA2-PSK with CCMP on 2.4 GHz and
`ipv4.method shared`; its password is read back with `GetSecrets` while the
page is open, and the QR code (`WIFI:T:WPA;S:…;P:…;;`) comes from
`crystal-ui`'s own encoder (`wifi_join_text` also writes `T:nopass`, `T:WEP`
and `H:true` for a hidden network). The proxy is the `proxy`, `proxy_http`,
`proxy_https`, `proxy_socks`, `proxy_ignore`, and `proxy_pac`
preferences. The shell turns them into `http_proxy`, `https_proxy`,
`ftp_proxy`, `all_proxy`, `no_proxy` (and upper case), or
`PX_FORCE_CONFIG=pac+URL` (`wpad://` without one), which libproxy, and with
it GLib and the ProxyResolver portal, reads. It gives them to every child
it starts and to the systemd and D-Bus activation environment, and restarts
`xdg-desktop-portal.service` when they change during a session. Off leaves
the environment alone. Sound uses the PulseAudio /
PipeWire-Pulse mixer live for output volume, output mute, balance, output
device selection, input device selection, input volume, microphone mute, app
stream volumes, the apps recording, and card profiles, reacting to server
subscription events (cards are re-read only on card events, over a separate
protocol-29 connection for profile availability). None of these are written
to `config.json`: the server keeps them. Over native PipeWire, volume and
mute of a sound card's sink or source go through the card device's active
`Route` (with `save`), as pipewire-pulse and wpctl do, so WirePlumber keeps
them per port; streams and virtual devices use the node's `Props`. Volume
changes keep each channel's balance, and levels show the loudest channel. The volume sliders apply while
dragged. The microphone test is a peak-detect record stream (25 peaks a
second, one float each) that exists only between Test and Stop or leaving
the page, so an idle Sound page records nothing. Alert
sound and volume feedback are stored as the `alert_sound` and
`volume_feedback` preferences and played by the shell: the sounds are
synthesized, uploaded once to the server's sample cache, and played by name,
so no audio files ship and no client keeps them resident. Choosing an alert
previews it. Mono audio has no native provider yet and is left out of the
native page. Displays reads the native DRM panel mode, sets
backlight brightness directly in sysfs or via `systemd-logind`'s `SetBrightness`
when sysfs is root-owned, and applies the idle screen-off timeout live in the
compositor. Battery updates on power-supply uevents for charge, time left,
health, and charge-limit state (writable when permitted by udev), alongside
power saver and the auto-saver threshold. Date & Time reads and updates the
host time zone and NTP through `systemd-timedated` (using interactive polkit
authorization) and updates the 12/24-hour clock live.

Keyboard (US/UK layout, repeat rate and delay, Caps Lock mapping, Right Alt as
Super) and Mouse & Touchpad (pointer speed, natural scrolling, tap to click,
two-finger click) persist in `crystal-config` and apply live in `crystal-comp`.
Layout changes travel through the watched configuration to the trusted shell,
which sends the compositor's layout request. Wallpaper › Wallpaper file ›
Browse… opens the `crystal-ui` file chooser (`widgets::file_chooser`), a modal
card over the window (full window when compact) like the GNOME and KDE open
dialogs: Places (Home, the XDG user directories, Computer), a breadcrumb with a
parent button, folders then PNG, JPEG, and BMP files (the formats wallpapers
decode; a profile picture stays PNG), and on the desktop a preview of the
selected image with its size. It starts in the current custom wallpaper's
folder, else Pictures, else Home. A click opens a folder or selects a file;
a double-click, Enter, or Set Wallpaper applies it. The accept button is enabled while a file is
selected; the shell's FileChooser portal enables it for a save once the name
is not empty (a browser download names the file) and always for a folder. Keys: arrows, Page Up/Down,
Home/End, type-ahead (letters typed within a second match a name prefix; one
letter repeated steps through the names starting with it), Backspace or Alt+Up for the parent, Ctrl+H for hidden
files, Escape to cancel. A picture that does not decode cannot be chosen. Folders
are read once on entry and not watched, so an open chooser makes no wakeups;
the chooser holds one preview of at most 440×280 pixels. The Wallpaper page's
hero shows a thumbnail of a custom wallpaper, held only while that page is
shown.

Preferences with no native consumer (refresh rate switching,
multi-screen, per-app battery usage, account administration,
firewall/encryption/permission records, and system locale) are either saved for
later use or shown as unavailable. Storage queries filesystem capacity
(`statvfs`) and mounted volumes (`/proc/mounts`) immediately when the page
opens, caches category/Trash/cache totals for 2 hours in
`$XDG_STATE_HOME/crystal/storage-scan.cache`, and recalculates on a bounded
background thread when stale (or on demand, or after cleanup), waking the UI
once through a `Waker` with zero idle wakeups. Software Update detects the
host package manager (`pacman`/`checkupdates`/`paru`/`yay`, `apt`, `dnf`, plus
`flatpak`), lists pending updates with version transitions and installed
packages/apps (filterable by source), streams live progress lines while
updating via `pkexec` (falling back to `crystal-onyx` when interactive
authorization or AUR updates are needed), and rescans once finished.
Flatpak updates are checked per installation and per enabled remote
(`flatpak remote-ls --updates --user|--system REMOTE`), so an unreachable
remote costs only its own updates and is named in the page's note; masked
refs (`flatpak mask`), which `flatpak update` never installs, are left out.
