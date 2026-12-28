# Quick Settings — UI Design Specification

Quick Settings replaces the earlier per-icon tray popups. One panel holds
every quick control, so only one surface is ever drawn and kept in memory.
See `ui_design_spec.md` for tokens and the glass material.

## Opening and placement

- **Desktop:** click the status button (Wi-Fi, volume, battery) on the right
  of the taskbar, or press Super+A. The panel is 360px wide and sits 8px
  above the taskbar, right-aligned 8px from the screen edge. It has an
  18px radius, glass, and 16px padding.
- **Phone:** tap the right side of the status strip. The panel spans the
  width minus 8px on each side, just below the strip.
- Escape, a click outside, or the trigger again closes it. It fades and
  rises 8px over 160ms.

## Layout, top to bottom

1. **Toggle tiles**, a grid of 14px-radius tiles, two per row. Each has a
   30px round icon chip, a bold label, and a state line. The chip turns
   `accent` when the tile is on.
   - **Wi-Fi:** the network name, or "Off".
   - **Bluetooth:** "On" or "Off".
   - **Do not disturb:** "Banners muted" or "Off".
   - **Power saver:** "No blur or motion" or "Off".
   - **VPN** (shield; only once a VPN is saved): the VPN's name while it
     is up, "Connecting…", "Off", or "Sign in from Settings" when it
     needs a user name and password. It switches the VPN that is up, else
     the one used last (`vpn` in `config.json`), else the first by name.
   - **Hotspot** (share icon; only once Refract › Network made one): the
     hotspot's name, "Starting…", "Off", or why it cannot start ("Wi-Fi is
     off", "Needs a cable or modem", "No internet to share", "Checking…",
     "Could not start"). The shell stops it when the connection it shares
     goes away.
2. **Sliders:** brightness (sun icon) and volume (speaker icon; it changes
   to a muted speaker at 0).
   **Device batteries:** under the sliders, one 12px caption row per
   connected Bluetooth device that reports a battery (headphones, mice,
   keyboards, controllers): its kind icon, its name, and the percentage
   right-aligned, in `text-2` (`error` at 15% or less).
   Hidden when no such device is connected.
3. **Window layout:** a label, then two radio cards side by side, Tiling and
   Floating. Each card has a small diagram (three tiles, or two overlapping
   windows) above its name. The selected card has a 2px `accent` ring and a
   faint accent fill. This is the same control as in Refract › Desktop & Windows and
   the taskbar layout button. On phones this section is
   hidden, because floating windows are off.
4. **Footer:** battery icon, percentage, and time left
   ("84% · about 6 h 10 min left") on the left. A settings button (opens
   Refract) and a power button (Lock, Sleep, Log out, Restart, Shut down) on the
   right.

## Energy

- Battery and backlight come from kernel uevents (netlink), volume from
  PulseAudio subscribe events, and the toggles from inotify on
  `config.json`. After a burst of uevents the shell stops listening until
  the next minute boundary and then catches up, because some battery
  drivers report twice a second. A battery report that changes nothing
  shown counts as such a burst, and reports queued by the minute keep the
  shell deaf for another minute, so a chatty driver costs no wakeup beyond
  the minute's. Network state follows NetworkManager's
  manager object, active connections' `StateChanged`, and profile
  additions and removals on the system bus; access-point chatter never
  reaches the shell.
- Device batteries come from BlueZ `Battery1` property signals. The shell
  keeps only connected devices, and signal-strength changes do not redraw.
- Wi-Fi, Bluetooth, volume, brightness, Do not disturb, and Power saver
  live in `config.json` and are shared with Refract. Wi-Fi and Bluetooth
  record the user's choice until Crystal has a radio control API.
- The panel is drawn when it opens and redrawn only when a value changes.
  Dragging a slider damages only the slider row.
- Power saver turns off blur and motion and caps the frame rate at 30 Hz.
  It turns on automatically at 15% battery.

## Usage panel

The usage applet sits left of the status button: a microchip icon with the
CPU percent, then a memory icon with memory in use (`7%  5.7 GB`). Phones
do not show it.

- **Opening:** click the applet. The panel is 320px wide, 8px above the
  taskbar, right-aligned like Quick Settings, with the same glass, radius,
  padding, and motion. Escape, a click outside, or the applet again closes
  it.
- **Layout, top to bottom:**
  1. **CPU:** microchip icon, "CPU", and the percent; an `accent` usage bar;
     "Average since the last update".
  2. **Memory:** memory icon, "Memory", and the amount in use; a usage bar;
     "5.7 GB of 16 GB in use". In use is total minus what the kernel reports
     available (`MemAvailable`), the same as the `used` column of `free`.
  3. **Apps:** a header ("Apps", with "CPU · Memory" on the right), then up
     to six apps ranked by memory. Each row has the app glyph (the Crystal
     logo for the desktop itself), the name, CPU percent, and memory
     (`52 MB`, `1.2 GB`). An app's memory is its private memory: its
     proportional share (Pss) of anonymous and shared-memory pages, so
     multi-process apps are not counted twice. File pages (binaries,
     libraries, fonts) are left out: the system drops them whenever any
     app needs the memory. Processes are grouped by app: the compositor and
     shell are one "Crystal" row, a process whose name matches an app's
     command is that app, and anything else keeps its process name. Only
     the user's own processes are listed, without the daemons that mount
     AppImages.
  4. A footnote: "Updates every 2 seconds".
- **Energy:** the closed tray samples `/proc/stat` and `/proc/meminfo` (and,
  with integrated graphics only, the user's GPU buffers, which memory in use
  leaves out) on the minute boundary, on mains power and on battery alike, so an idle
  desktop lets the CPU stay in deep sleep. It redraws the taskbar only when
  the formatted CPU or memory text changes. While the usage panel is open,
  it and the tray refresh every 2 seconds, with per-process `/proc` scans.
  On phones (which hide the usage applet), the timer is off.

## Block sleep

A one-click eye toggle sits in the system tray between the usage applet and
the status button. When active, its button highlights and the eye turns
`accent`, and toggling it shows an OSD pill ("Sleep blocked" / "Sleep
allowed").

- **Behaviour:** holds a `systemd-logind` `idle:sleep` block inhibitor file
  descriptor (zero wakeups, released automatically on toggle-off or exit) and
  disables the compositor's idle screen-blank timer until turned off.
- **State:** `block_sleep` in `config.json`, also searchable from Start.
