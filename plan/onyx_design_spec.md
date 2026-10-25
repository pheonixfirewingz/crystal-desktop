# Onyx (Terminal) — UI Design Specification

Onyx is the official, GPU-accelerated terminal emulator for the Crystal Desktop environment.

## Overall Layout
- **Style**: Chromeless, edge-to-edge text. The terminal grid sits entirely flush against the window frame without chunky internal borders or padding.
- **Background**: Semi-transparent glass (`Glass-md`). This provides a subtle blur and dark tint that lets the wallpaper bleed through while maintaining perfect text legibility and contrast.

## Tab Management
- **Style**: Multi-tab support. Tabs are rendered inside the client area at the very top as "floating glass pills".
- **Visibility**: The tab bar is **completely hidden** when only one terminal session is open, maximizing vertical space.
- **New Tab**: Because the '+' button is hidden when there is only one tab, users can open a new tab via a Right-Click Context Menu ("New Tab") or the `Ctrl+Shift+T` keyboard shortcut. This reveals the tab bar.
- **Active State**: The active tab has a subtle cyan glow/border to indicate focus.
- **Closing**: Tabs have an 'X' button that only appears on hover or when the tab is active. Users can also middle-click anywhere on the pill to close the tab.

## Scrollbar
- **Behavior**: Auto-hiding transparent overlay.
- **Style**: A thin, custom scrollbar thumb that appears only during scroll events and fades out afterward, ensuring it never permanently eats into the terminal grid's column count.

## Typography & Colors
- **Font**: JetBrains Mono (monospace).
- **Cursor**: Block cursor matching the system accent color (Cyan).
- **Colors**: Standard ANSI colors utilizing the Crystal theme palette (e.g., success green for directories, accent cyan for prompts).
