# System Tray Widgets — UI Design Specification

System Tray Widgets are quick-access controls originating from the Crystal Desktop taskbar. They provide immediate access to core system settings without needing to open the full Refract (Settings) app.

## Overall Layout

- **Trigger**: Click on taskbar tray icons (Network, Sound, Battery).
- **Layout**: Individual Popups. Clicking an icon opens only its specific control popup.
- **Position**: Floating 8px above the taskbar, horizontally aligned near the tray area on the bottom right.
- **Style**: Rounded `Surface-1` glass cards (`radius-lg`) with `border-dim`, sharing the consistent glassmorphism aesthetic of the launcher and context menus.

---

## Specific Widgets

### Sound
- A horizontal range slider for adjusting the main system volume.
- A quick toggle switch for muting/unmuting the audio output.

### Network
- A list of available and known Wi-Fi networks (SSIDs) showing connection status (Connected, Saved, Open, Secured).
- A master toggle switch to quickly enable or disable Wi-Fi.

### Battery
- **Hero Display**: A large battery icon accompanied by the current percentage in bold text.
- **Status text**: Estimated time remaining (e.g., "4 hrs 12 mins remaining") or charging status.
- **Controls**: A quick toggle switch for enabling "Power Saver" mode.
