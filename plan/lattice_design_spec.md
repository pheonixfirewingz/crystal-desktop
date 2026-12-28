# Lattice (File Manager) — UI Design Specification

Lattice is the official file manager for the Crystal Desktop environment.

## Overall Layout

Lattice uses a "Modern Floating Layout" that avoids heavy chrome in favor of floating glass panels and a clean hierarchy.

### Tab Management
- **Style**: Traditional browser-like attached tabs (unlike Onyx's floating pills) with top-rounded corners (`8px 8px 0 0`). The tabs sit in a frosted strip immediately below the window titlebar, visually connecting to the toolbar below them.
- **Visibility**: Always visible in window mode, with each tab showing its folder/place glyph and a `'+'` button beside the tabs to open a new tab. The close `'X'` button appears when more than one tab is open.
- **New Tab & Navigation**: Click `'+'`, press `Ctrl+T`, middle-click any folder or sidebar Place, or right-click a folder/Place -> "Open in new tab". Switch tabs with clicks, `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+PageUp` / `Ctrl+PageDown`, or `Ctrl+1`–`Ctrl+9`. Close with `'X'`, middle-click, or `Ctrl+W`. Each tab remembers its scroll position, selection, and collapsed groups.
- **Background**: The active tab blends seamlessly into the page background (`window page`), while inactive tabs use a recessed shade (`hover`).
- **Drag and Drop**: Files and folders can be dragged out of Lattice or Desktop mode via Wayland `wl_data_device` (`text/uri-list` and plain-text fallback) and dropped into another Lattice window, a folder, a sidebar Place (including Trash), a tab, the Desktop (onto its Trash, which trashes them, or a folder icon, which moves them into it), Onyx (inserts shell-quoted paths), Beryl (opens dropped files in tabs), or external Wayland apps. Drag moves by default and copies when `Ctrl` is held.

### Toolbar
- **Height**: 44px, with no divider line. The bar sits on the frosted page.
- **Breadcrumb Trail**: For navigation, replacing the traditional text path input with clickable segment pills, all inside one 32px `window panel` bubble.
- **Right-aligned Actions**: A floating New folder button. Grid and List are in the background menu.

### Left Sidebar
- **Style**: Flush Left Panel (attached to the left edge of the window, sitting underneath the toolbar).
- **Background**: Completely transparent: it shows the full window glass. Separated from the main grid only by a subtle 1px right border.
- **Content**: Home, then the XDG user directories that exist (Desktop, Documents, Downloads, Music, Pictures, Videos, Projects, Templates, Public, read from `~/.config/user-dirs.dirs`; an entry set to home itself is unset), Trash, and starred pinned folders.
- **Devices** (a caption, shown when there are any): removable and non-system drives from UDisks2 (label, or model and size; "(locked)" for an encrypted one), then phones over MTP. Clicking one mounts it (asking for the password of a LUKS drive) and opens it; an eject button unmounts it, locks it again, and powers it off or ejects it. Drives follow UDisks2's signals, phones follow USB hot-plug events; nothing is polled. Phones open through an MTP FUSE helper (jmtpfs, simple-mtpfs, or Android File Transfer).
- **Network**: the shares that are connected, each with an eject (disconnect) button, then **Connect to server…**: an address (`sftp://name@host/folder`, `smb://server/share`, `davs://host/path`, `ftp://host`, or a bare host for SFTP) and, when the server asks, a password typed into the mount program's own prompt. Each share is its own FUSE mount under `$XDG_RUNTIME_DIR/crystal/mounts`, with no session daemon: SFTP through sshfs, and SMB, WebDAV, and FTP through `rclone mount` (files opened for writing are staged in rclone's disk cache). rclone has no prompt, so Lattice tries without a password and asks for one when the server refuses; rclone gets the password obscured in a configuration file only the user can read (in `$XDG_RUNTIME_DIR/crystal/rclone`, read by `rclone mount --daemon` and the daemon it starts, and deleted once the share is mounted; files left by a Lattice that ended mid-mount are swept after five minutes), never in its environment or on a command line. WebDAV checks the password only when a file is read, so after rclone mounts, Lattice reads the share's top folder once; if that fails it unmounts and asks for the password again, so a wrong password never leaves a mount behind. Without sshfs or rclone, shares go through GVFS (`gio mount`). The first SFTP connect to a server none of the `known_hosts` files ssh is set up with lists (its `UserKnownHostsFile` and `GlobalKnownHostsFile`, its `HostName`, `Port`, and `HostKeyAlias`, read with `ssh -G`, which gets 5 seconds and is always reaped; OpenSSH's defaults when that fails) asks **Trust this server?** with its key fingerprints (from `ssh-keyscan` and `ssh-keygen -l`); trusting adds the keys to the first `UserKnownHostsFile` (`~/.ssh/known_hosts` by default), and sshfs then runs with `StrictHostKeyChecking=yes`, so a different key is refused. Drive and share jobs run one at a time on a helper thread; up to four more wait in a queue, and past that the status line asks the user to wait. UDisks signals that arrive while the drive list is being read cause one more read, not one per signal.
- **User directory glyphs**: each user directory has its own glyph (display, file lines, download, music, image, film, code, layer group, share nodes). Places and list rows show it in place of the folder; the grid and desktop icons draw it at 40% size on the folder's body (`on accent` on the accent folder, `window` on the desktop's `text` folder).
- **Items**: Flat and clean. No background at rest, subtle fill on hover, distinct highlight on selection. Sections include small collapsible chevrons.

### Main Area
- **Background**: A bubble layout (see `ui_design_spec.md`). The whitespace is 55–60% frosted (`window page`), and the file view sits in one bubble.
- **Default View**: File Grid view.
- **Scrolling**: Scrollable region with auto-hiding custom glass scrollbars.

### Desktop Mode
- **Architecture**: A special borderless, transparent instance of Lattice runs full-screen pinned to the bottom of the window stack (just above the wallpaper layer) to render the desktop icons and handle drag-and-drop / lasso selection.
- **Clicks**: a click selects an icon; pressing an icon selects it, and dragging it moves it (the whole selection when the icon is part of one). A double click within the double-click time (Refract › Mouse & Touchpad) opens it: a folder in a Lattice window; a program (an executable file, an AppImage, a `.desktop` or `.flatpakref` file) runs (an AppImage, launcher, or Flatpak reference after a one-time confirmation); any other file opens in its default app. A file without the executable bit (other than an AppImage, launcher, or Flatpak reference, which always ask first) never runs. On phones one tap opens.
- **Placement Logic**: Icon placement supports a hybrid mode. By default, icons can be placed freely, but a "Snap to Grid" toggle is available in Refract (Settings) and via the desktop context menu to force strict grid alignment.
  - **Free (Snap to Grid off)**: icons not placed freely fill the grid in order. Dropping an icon on a cell that shows a grid icon (or Trash) moves it to that place in the order, as below, and takes it out of free placement. Dropping it on empty space places it freely, where it stays. Grid icons have "Move earlier" and "Move later"; freely placed ones do not.
  - **Ordered grid (Snap to Grid on)**: icons fill the grid column by column, Trash first. Dropping an icon on any cell moves it to that place in the order and the icons after it shift along. The icon menu adds "Move earlier" and "Move later". Moving an icon switches Sort by to **Custom**; choosing Name or Date modified leaves it, and Custom returns to the saved order. Files the custom order does not list yet follow it, as sorted.
  - Placements, the custom order, and whether it is on are saved in `$XDG_STATE_HOME/crystal/desktop-layout` (default `~/.local/state`), at most 1024 of each, by file name. They are written only when an icon moves or the sort changes; files that are gone are dropped on save.

---

## Item Styling (Grid View)

File and folder representation mimics the taskbar logic for consistency.

- **Grouping**: All files and folders share one bubble: a `window panel` card with a 14px radius, a 1px `edge` ring, and 6–8px padding. Inside it are two sub-groups, Folders first, then Files, each in natural name order (case ignored, `file2` before `file10`). Files are never split by extension: `.txt`, `.md`, images, and everything else share the Files group. A sub-group with no items is hidden.
- **Sub-group header**: A 30px row with a 12px chevron, the group name in semibold, the count in `text 2` ("Folders (4)"), and a 1px `edge` rule filling the rest of the row. Clicking the header collapses or expands that sub-group. The chevron points down when the group is open and right when it is closed. Each window remembers its collapsed groups.
- **Default (Rest)**: Items inside a group are flat: an icon with its label below, on no fill of their own, in a grid with a 4px gap.
- **Thumbnails**: in the grid, images, videos, documents, and audio with cover art show a 48px thumbnail with 6px corners in place of the glyph. They come from the shared freedesktop.org cache (`~/.cache/thumbnails`); missing ones are made on one background thread, for the files on screen first and then the nearest around them (PNGs scaled by Lattice, everything else by the installed thumbnailers, each given 10 seconds). Thumbnailers run under bubblewrap, as in GNOME: no network, no home, a read-only `/usr`, the one input file, and an empty `/tmp` for the output, with limits on memory, CPU time, and file size. Without a working bubblewrap they get only those limits, an empty environment, and no network where the kernel allows it, and files from Downloads, Trash, the cache, other disks, removable media, network mounts, and anywhere outside home get no thumbnailer. Failures are remembered, and at most 128 decoded thumbnails stay in memory, only for the folder on screen: those on screen and the nearest around them. Scrolling moves that window; work for files scrolled past is dropped, and the thumbnails seen longest ago make room, so scrolling back decodes only what was dropped. As the thumbnail specification asks, the cache folders Lattice writes are 0700 and its thumbnails 0600, because they show private pictures and documents.
- **Hover**: A `hover` fill with a 12px radius. There is no scale animation, so hovering costs one small repaint.
- **Selected**: A faint `accent` fill with a 1px `accent` ring at 50% opacity.

---

## Context Menus

Lattice uses Crystal's shared context menus (see Context menus in
`ui_design_spec.md`): a right-click menu with a quick-action strip and
flyout submenus on the desktop, and a long-press action sheet on phones.
The desktop surface (Lattice desktop mode) uses the same menus.

### File and folder menu
Strip (icons): Cut, Copy, Rename, Delete. These are not repeated as rows.
Rows: Open · Open in new window (folders) · Open in new tab (folders in a Lattice window) · Open with ▸ (Beryl or Onyx for
files, Lattice or Onyx for folders) · Extract here (archives) · Compress… · Copy path · Add to Places / Remove from Places (folders) · Pin to taskbar / Unpin from taskbar (programs) · Properties.
In Trash: Restore · Delete forever · Properties.

### Background menu
View ▸ (Grid, List, Show hidden files) · Sort by ▸ (Name, Date modified) ·
New ▸ (Folder, Text file) · Paste · Empty Trash (in Trash) · Open terminal
here · Properties.

### Behavior
- **Clipboard:** Cut and Copy keep one item. Paste copies it, or moves it
  for a cut, and makes the name unique ("notes (2).txt"). A cut item is
  drawn at 50% until pasted. A copy keeps permissions. A move to another
  disk also keeps dates, and deletes the original only once the copy is
  written to that disk.
- **Rename** happens in place. The label becomes a field with the name
  selected up to the extension. Enter or clicking away saves, Escape
  cancels. New folders and files start in rename.
- **Copying, moving, trashing, restoring, and deleting** run on a
  background thread, so a large folder, a full Trash, or a hung network
  mount never stops the window. A card shows the item, a progress bar,
  and the bytes done, with **Stop** and **Hide** (Escape, or a click
  outside, hides it and the status line shows the percentage). Stop
  removes an unfinished copy at once; a move keeps its source until the
  copy is on the other disk. Operations started meanwhile wait their turn
  (at most 16).
- **Folders are read on a helper thread**, which also sets up the
  folder's watch. The window waits 150 ms for it, then goes on and shows
  "Waiting for the folder…" until it arrives, so a slow or hung network
  mount never freezes it. A folder that fails at once leaves the window
  where it was. At most four reads may be stuck at once; past that a
  folder "is not responding".
- **Trash** remembers where each item came from, so Restore puts it back.
  Each disk has its own Trash, as the freedesktop.org Trash specification
  says: the home Trash for the disk that holds it, and `.Trash/$uid` (when
  an administrator made a sticky `.Trash`) or `.Trash-$uid` at the top of
  any other disk, so trashing on a USB drive never copies to the home disk.
  A disk with no Trash (read-only, or no permission) says so. The Trash
  view and Empty Trash take in the Trashes of the mounted disks too
  (never network mounts).
- **Delete forever** and **Empty Trash** ask first ("Delete “name”
  forever?", "Empty Trash?": This cannot be undone), with Cancel and
  Delete (Enter deletes, Escape cancels).
- **Add to Places** pins a folder to the sidebar with a star glyph.
- **Compress…** asks for the archive name and its format: ZIP
  (DEFLATE-compressed, already-compressed files stored) or tar.gz, written
  by Lattice itself, and tar.zst, tar.xz, or 7z through libarchive's
  `bsdtar` when it is installed. Progress shows with Cancel.
- **Extract here** unpacks an archive into a new folder named after it.
  ZIP, tar, and tar.gz are read by Lattice (checking every CRC); tar.zst,
  tar.xz, tar.bz2, 7z, RAR, ISO, ZIP64, and encrypted ZIPs go through
  `bsdtar` or 7-Zip. Absolute paths, `..`, links, and devices are never
  extracted, and extraction stops before it outgrows the free space.
- **Programs** open by running. `crystal_ui::runner` picks the runner, the
  same one the taskbar uses: a configured runner by extension first
  (`config.json` `runners`, for example Wine for `.exe`), then an AppImage
  (ELF with an `.AppImage` name or the `AI` magic), then a native ELF whose
  execute bit is set. An ELF without the bit opens like any other file.
  AppImages, `.desktop` launchers, `.flatpakref` references, and configured
  runners unless they set `"confirm": false`, ask first: a "Run “name”?"
  card with Cancel and Run (Enter runs, Escape cancels). A launcher or
  reference needs no execute bit, so one saved from a browser would
  otherwise run its `Exec` on a double-click; its card shows the command it
  runs (control and bidi-override characters shown as `?`). A launcher or
  reference only root can have written (`/usr/share/applications`) runs
  without asking. Confirmed files are kept in `$XDG_DATA_HOME/crystal/trusted-apps`
  (at most 256). Replacing or editing the file asks again. An AppImage
  without its execute bit gets one when it runs. Programs start in their
  own folder.
- **Pin to taskbar** adds a program's path to `taskbar_pins`.
  `crystal-lattice --run <file>` opens the file's folder and runs it,
  asking first if needed. The shell uses it for pinned programs that have
  not been confirmed.
- **List view** shows one row per item: icon, name, date modified, and
  kind.
- **Show hidden files** is persisted in `config.json` (`preferences.show_hidden_files`) and can be toggled from `View ▸ Show hidden files`, `Ctrl+H`, or the **Properties** card.
- **Keyboard:** Enter opens, F2 renames, Delete moves to Trash, Ctrl+H
  toggles hidden files, Ctrl+C/X/V copy, cut, and paste (pasting into the
  same folder makes a numbered copy), Ctrl+Shift+N makes a new folder,
  Ctrl+Shift+C copies the path, and Alt+Enter shows Properties.
- **Phone:** a tap opens an item (no double-tap), and a long-press opens
  its action sheet.

### Desktop mode
The desktop shows Trash and the contents of `~/Desktop`. Desktop items have
the full file menu. The desktop menu adds icon size (Large, Medium, Small),
Show desktop icons, and Sort by (Name, Date modified, Custom).

---

## Window Integration
- Built using the Crystal Desktop GUI framework.
- Uses standard server-side window decorations (glass titlebar with standard control buttons).
- Conforms to the 4px base spacing grid and the 12px window radius.

## Phone

On phone screens the Places sidebar becomes a **drawer**.

- A menu button (Font Awesome `bars`) at the left of the toolbar opens it.
  So does swiping right from the window's left edge.
- The drawer slides in from the left over 220ms. It is `min(280px, 80%)`
  wide, uses the glass material with an 18px radius on its right corners,
  and casts a shadow to the right. A 28% black scrim dims the files behind
  it.
- Rows are 44px high at 15px, so they are easy to tap.
- Tapping a place opens it and closes the drawer. Tapping the scrim, or the
  menu button again, closes it without changing anything.
- Desktop mode shows its icons only on the home screen.
