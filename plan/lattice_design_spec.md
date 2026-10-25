# Lattice (File Manager) — UI Design Specification

Lattice is the official file manager for the Crystal Desktop environment.

## Overall Layout

Lattice uses a "Modern Floating Layout" that avoids heavy chrome in favor of floating glass panels and a clean hierarchy.

### Tab Management
- **Style**: Traditional browser-like attached tabs (unlike Onyx's floating pills). The tabs sit immediately below the window titlebar, visually connecting to the top bar below them.
- **Visibility**: The tab bar is **completely hidden** when only one tab is open to maximize vertical screen space.
- **New Tab**: Because the '+' button is hidden when there is only one tab, users can open a new tab via `Ctrl+T`, Middle-clicking a folder, or Right-clicking a folder -> "Open in New Tab". This reveals the tab bar.
- **Background**: The active tab blends seamlessly into the top bar's background color, while inactive tabs use a darker, recessed shade.
- **Behavior**: Clicking '+' opens a new tab. Tabs have an 'X' to close.

### Top Bar
- **Height**: Compact 36px to minimize vertical chrome space below the window decorations.
- **Breadcrumb Trail**: For navigation, replacing the traditional text path input with clickable segment pills.
- **Right-aligned Actions**: Floating icon buttons for View Options (Grid/List), New Folder, and Search.

### Left Sidebar
- **Style**: Flush Left Panel (attached to the left edge of the window, sitting underneath the top bar).
- **Background**: Completely transparent (inherits the window's main glass background). Separated from the main grid only by a subtle 1px right border.
- **Content**: Quick locations (Home, Documents, Downloads, Pictures, System).
- **Items**: Flat and clean. No background at rest, subtle fill on hover, distinct highlight on selection. Sections include small collapsible chevrons.

### Main Area
- **Default View**: File Grid view.
- **Scrolling**: Scrollable region with auto-hiding custom glass scrollbars.

### Desktop Mode
- **Architecture**: A special borderless, transparent instance of Lattice runs full-screen pinned to the bottom of the window stack (just above the wallpaper layer) to render the desktop icons and handle drag-and-drop / lasso selection.
- **Placement Logic**: Icon placement supports a hybrid mode. By default, icons can be placed freely, but a "Snap to Grid" toggle is available in Refract (Settings) and via the desktop context menu to force strict grid alignment.

---

## Item Styling (Grid View)

File and folder representation mimics the taskbar logic for consistency.

- **Default (Rest)**: Minimal icons with text labels below. Completely transparent background.
- **Hover**: Frosted glass background (`Glass-hi`) matching the taskbar icons, accompanied by a subtle scale animation (`scale(1.1) + translateY(-2px)`).
- **Selected**: Cyan glow and/or border around the glass background to indicate selection.

---

## Context Menus

Lattice provides custom contextual menus instead of relying on default browser/OS menus to maintain maximum immersion.

### File Context Menu
Triggered by right-clicking any file or folder (both in standard window mode and Desktop Mode).
- **Open**: Opens the item. If it is a folder, it navigates Lattice; if it is a file, it opens the associated app (e.g., Onyx).
- **Open in New Tab**: *Dynamic*. This option is only visible if the selected item is a folder.
- **Copy**: Copies the item to the clipboard.
- **Delete**: Moves the item to the Trash (styled with the error color).

### Background Context Menu
Triggered by right-clicking the empty space within the Lattice grid or sidebar.
- **New Folder**: Creates a new directory.
- **New File**: Creates a new text file.
- **Paste**: Pastes an item from the clipboard.
- **Properties**: Shows information about the current directory.

---

## Window Integration
- Built using the Crystal Desktop GUI framework.
- Uses standard server-side window decorations (glass titlebar with standard control buttons).
- Conforms to the 4px base spacing grid and 12px border radii (`radius-lg`).
