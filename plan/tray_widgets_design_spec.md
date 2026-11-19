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

1. **Toggle tiles**, a 2×2 grid of 14px-radius tiles. Each has a 30px
   round icon chip, a bold label, and a state line. The chip turns
   `accent` when the tile is on.
   - **Wi-Fi:** the network name, or "Off".
   - **Bluetooth:** "On" or "Off".
   - **Do not disturb:** "Banners muted" or "Off".
   - **Power saver:** "No blur or motion" or "Off".
2. **Sliders:** brightness (sun icon) and volume (speaker icon; it changes
   to a muted speaker at 0).
3. **Window layout:** a label, then two radio cards side by side, Tiling and
   Floating. Each card has a small diagram (three tiles, or two overlapping
   windows) above its name. The selected card has a 2px `accent` ring and a
   faint accent fill. This is the same control as in Refract › Desktop & Windows and
   the taskbar layout button. On phones this section is
   hidden, because floating windows are off.
4. **Footer:** battery icon, percentage, and time left
   ("84% · about 6 h 10 min left") on the left. A settings button (opens
   Refract) and a power button (Lock, Sleep, Restart, Shut down) on the
   right.

## Energy

- Battery, network, and volume values come from event sources (D-Bus
  signals, netlink, inotify). Where only polling is possible, they are
  sampled at most once a minute, on the clock's minute boundary.
- The panel is drawn when it opens and redrawn only when a value changes.
  Dragging a slider damages only the slider row.
- Power saver turns off blur and motion and caps the frame rate at 30 Hz.
  It turns on automatically at 15% battery.
