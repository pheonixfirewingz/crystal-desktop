# Settings App — UI Design Specification

The Settings app provides a unified interface for configuring the Crystal Desktop environment.

## Overall Layout

The Settings app utilizes a clean, two-pane navigation structure similar to the Lattice file manager.

### Left Sidebar
- **Style**: Flush left panel (attached to the left edge of the window, underneath the titlebar).
- **Background**: Completely transparent (inherits the window's main glass background). Separated from the main area only by a subtle 1px right border.
- **Categories**: 
  - Display
  - Network
  - Personalization
  - Privacy
  - About
- **Items**: Flat and clean. No background at rest, subtle fill on hover, distinct highlight on selection.

### Main Area
- **Style**: Standard glass or surface background, displaying the configuration options for the currently selected sidebar category.
- **Content**: Dynamically changes based on the selected sidebar tab.

### Content Specifics
- **Personalization**: Includes a toggle for "Desktop Icon Snapping" which controls whether Lattice desktop icons are placed free-form or snap to a rigid grid.

---

## "About" Integration

The traditional standalone "About" app is replaced by an "About" tab within the Settings app.
- **Position**: Located at the bottom of the left sidebar categories.
- **Content**: Displays Crystal Desktop version information, system hardware specs, and legal/license details.
