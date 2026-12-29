# Onyx (Terminal) — UI Design Specification

Onyx is the official terminal emulator for the Crystal Desktop environment.

## Overall Layout
- **Style**: Chromeless, edge-to-edge text. The terminal grid sits entirely flush against the window frame without chunky internal borders or padding.
- **Background**: Terminal glass, the one exception to the reading layer. The whole window, title bar included, is one even layer: the `window` colour at 72% over the blur, with no line under the title bar. More of the desktop shows through than in other apps. That trades a little legibility for the classic see-through terminal look, which is acceptable for a terminal. Users who want something else can install another terminal. With blur off, in power saver, or with Increase contrast or Reduce transparency on, it is the solid window colour, so its text meets WCAG AA contrast.

## Tab Management
- **Style**: Multi-tab support. Tabs are rendered inside the client area at the very top as "floating glass pills".
- **Visibility**: The tab bar is **completely hidden** when only one terminal session is open, maximizing vertical space.
- **New Tab**: Because the '+' button is hidden when there is only one tab, users can open a new tab via a Right-Click Context Menu ("New Tab") or the `Ctrl+Shift+T` keyboard shortcut. This reveals the tab bar.
- **Active State**: The active tab has a 1px `accent` ring to indicate focus.
- **Closing**: Tabs have an 'X' button that only appears on hover or when the tab is active. Users can also middle-click anywhere on the pill to close the tab.

## Scrollbar
- **Behavior**: Auto-hiding transparent overlay.
- **Style**: A thin, custom scrollbar thumb that appears only during scroll events and fades out afterward, ensuring it never permanently eats into the terminal grid's column count.

## Typography & Colors
- **Font**: Geist Mono, falling back to JetBrains Mono.
- **Cursor**: Block cursor in the system `accent` colour.
- **Colors**: Standard ANSI colors from Crystal's adaptive palette (e.g., success green for directories, `accent` for prompts).

## Behavior
- Each tab owns a Linux pseudoterminal running the configured shell, its own terminal state, and bounded scrollback. Window resizes reach the PTY through `TIOCSWINSZ`.
- Onyx polls its PTYs in the app's one poll set, with no reader threads, and redraws at most once per compositor frame.
- Dragging selects cells. `Ctrl+Shift+C` and `Ctrl+Shift+V` copy and paste through the Wayland clipboard; `Ctrl+Shift+F` opens incremental search with highlighted matches. Search ignores case (Unicode, so `É` finds `é`) and keeps the newest 10,000 matches. While it is open, new output searches only the lines it added and the screen.
- At most 1 MiB of input waits for a program that is not reading. A paste that does not fit is cut, and a note says how much was left out.
- `Ctrl`+click opens an OSC 8 link (`http`, `https`, `mailto` and `file` only). When the link's visible text is not its target, Onyx first asks "Open this link?", showing both.
- When a tab's shell exits, the tab says so on its last line and stays until it is closed.
- Programs may set the clipboard with OSC 52 only once the user allows it. Anything printed can send one (`cat` of a download, `ssh` output, a commit message), and the next paste would run it, so the first request in each tab asks "Let this tab set the clipboard?", showing the start of the text: **Allow for this tab** (Enter) or **Don't allow** (Escape). Keys answer the question and never reach the program. The answer holds until the tab closes. Clipboard reads (`?`) are never answered.
- `Ctrl+Shift+T` opens a tab (at most 16), `Ctrl+Shift+W` closes one, and `Ctrl+Tab` and `Ctrl+Shift+Tab` cycle. `Ctrl+PageUp` and `Ctrl+PageDown` stay with the programs in the terminal.
- The right-click menu is the shared context menu (an action sheet on phones), drawn inside the window.
- `--command COMMAND` and `--tabs 1..8` give deterministic sessions for debugging and goldens.

## Phone

On phone screens Onyx fills the screen with no title bar. Tabs stay as pills at the top.
