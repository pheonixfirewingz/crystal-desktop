# Crystal Core Applications — Design & Behavior Specification

Unified design and behavior reference for Crystal's five built-in apps. Shared window chrome, glass layers, tokens, context menus, and accessibility rules live in [design.md](design.md), [framework.md](framework.md), and [accessibility.md](accessibility.md).

---

## Onyx (Terminal)

### Layout & Visuals
- **Chromeless grid:** Edge-to-edge terminal cells sit flush against the window frame with no internal borders or padding.
- **Terminal glass (reading-layer exception):** The entire window—title bar included, with no divider line—is one even layer of `window` at 72% opacity over blur. With blur off, in power saver, or with Increase contrast / Reduce transparency enabled, it falls back to solid `window` so text meets WCAG AA contrast.
- **Tabs:** Floating glass pills at the top of the client area. **Hidden when only one tab is open** to maximize vertical space; open a second tab via right-click "New Tab" or `Ctrl+Shift+T` (max 16 tabs). Active tab has a 1px `accent` ring; close `'X'` appears on hover or when active; middle-click closes.
- **Scrollbar:** Auto-hiding thin transparent overlay thumb appearing only during scroll events (never consumes column count).
- **Typography & colors:** Geist Mono (fallback JetBrains Mono); block cursor in `accent`; standard ANSI colors from Crystal's adaptive palette (e.g., success green for directories, `accent` for prompts).

### Behavior & Security
- **PTY & polling:** Each tab owns a Linux PTY running the configured shell, its own terminal state, and bounded scrollback. Resizes reach the PTY via `TIOCSWINSZ`. All PTYs are polled in the app's single poll set (no reader threads), redrawing at most once per compositor frame. When a shell exits, the tab notes it on the last line and stays open until closed.
- **Input cap:** At most 1 MiB of input queues for a non-reading program; an oversized paste is truncated with a note stating how much was left out.
- **Selection, search & links:** Drag selects cells; `Ctrl+Shift+C`/`V` copy/paste via Wayland clipboard. `Ctrl+Shift+F` opens incremental Unicode case-insensitive search (`É` matches `é`), retaining the newest 10,000 matches and searching only new lines + screen as output arrives. `Ctrl`+click opens OSC 8 links (`http`, `https`, `mailto`, `file` only); when visible text differs from target, Onyx prompts "Open this link?" showing both.
- **OSC 52 clipboard guard:** Clipboard reads (`?`) are never answered. The first OSC 52 write per tab prompts "Let this tab set the clipboard?" showing the start of the text—**Allow for this tab** (`Enter`) or **Don't allow** (`Esc`). Keys answer the prompt and never reach the program; the decision holds until the tab closes.
- **Shortcuts:** `Ctrl+Shift+T` new tab (max 16), `Ctrl+Shift+W` close tab, `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle tabs. `Ctrl+PageUp` / `Ctrl+PageDown` stay with terminal programs.
- **Context menu & CLI:** Uses the shared context menu (action sheet on phones) drawn inside the window. `--command COMMAND` and `--tabs 1..8` provide deterministic sessions for debugging and goldens.
- **Phone:** Fills the screen with no title bar; tabs remain as pills at the top.

---

## Beryl (Notes)

Notepad++-style tabbed text and notes editor.

### Layout
- **Chrome:** Standard 30px title bar (`file — Beryl`), compact glass toolbar, and attached tab bar (`new 1`, `new 2`, open files, `+` and close buttons).
- **Files sidebar:** Collapsible; 228px on desktop, full-width toggle on phones.
- **Editor:** Inline find and replace bar; reading-layer editor with optional line numbers, Geist 13.5px at 1.6 line height, soft wrapping, double-click word selection, and highlighted search matches.
- **Status bar:** 26px bar showing saved/scratchpad state, cursor line and column, line and character counts, size, and UTF-8 encoding.
- **Phone:** Editor fills the app area with no title bar.

### Session, Saving & Backups
- **Startup & restore:** Launched without a file, restores open files and unsaved scratchpad buffers from `$XDG_STATE_HOME/crystal/beryl-session/` (pinned and recent lists sit beside it in `beryl.json`, kept out of `$XDG_CONFIG_HOME` so saving wakes no other process; legacy copies in `$XDG_CONFIG_HOME/crystal/` migrate once). Without a saved session, opens `~/notes.txt` if present, else an unsaved `new 1` scratchpad (no file on disk).
- **Closing:** Closing or deleting the last tab opens a fresh `new 1`. Closing the window saves dirty files and keeps unsaved scratch tabs.
- **Autosave & conflicts:** Edits autosave silently 1s after the last keystroke (5s in power saver). Save As onto an existing file asks "Replace “name”?" (Cancel returns to the name / Replace). If another program modified the file (size or mtime differs), Beryl never overwrites silently: autosave stops with an error, and Save asks "“name” changed on disk" (Replace, or Cancel to use Save As).
- **Session lock:** One Beryl process owns the session via an exclusive lock on `beryl-session/lock`. A second window opened without a file keeps drafts in memory only and says so.
- **Crash-safe scratch backups:** Each new scratch tab reserves its backup file exclusively (a tab that cannot reserve one is neither written nor listed until a later write reserves it). A scratch buffer counts as saved only once the session index listing it is written; on write failure, Beryl shows the error, retries every 30s, and quits only on a second close while the warning is still shown and no tab text changed. Closed-tab backups are deleted once an index without them is written or on next launch; overflow exception: past 256 pending removals during persistent write failures, the oldest backup is removed immediately even if the last written index still lists it.

### Shortcuts & Budgets
| Keys | Action |
|---|---|
| `Ctrl+N`, `Ctrl+T` | New scratch tab |
| `Ctrl+O` | Open a file with the file chooser, in a tab |
| `Ctrl+W` | Close the find bar, else the tab |
| `Ctrl+Tab`, `Ctrl+Shift+Tab` | Next / previous tab (also `Ctrl+PageDown`, `Ctrl+PageUp`) |
| `Ctrl+S` | Save (Save As for scratch tab), with a "Note saved" notification |
| `Ctrl+Shift+S` | Save As |
| `Ctrl+F`, `Ctrl+H` | Find / Find and Replace (`F3` and `Shift+F3` step matches) |
| `Ctrl+G` | Go to line |
| `Ctrl+D` | Duplicate line or selection |
| `Ctrl+B` | Show or hide the files sidebar |
| `Ctrl+L` | Toggle a Markdown checklist item (`- [ ]`, `- [x]`) |
| `Ctrl+Shift+D` | Insert today's date |
| `F2` | Rename the file |

- **Budgets:** Notes max 1 MiB. Undo/redo share up to 100 edit deltas and 2 MiB of payload. Focused caret stops blinking after 10s without input and stays steady when motion is off or power saver is on.

---

## Opal (Image Viewer)

Glyph `opal` (oval opal cabochon framing a landscape with a glint) in `#a855f7`; app ID `crystal.opal`; Start label "Image Viewer". Offered by Lattice under Open with. Its desktop entry (`session/crystal.opal.desktop`) lists only supported types so Refract › Default Apps › Images does not claim HEIF, AVIF, or TIFF.

### Formats, Decoding & Limits
- **Built-in (`crystal-image`, shared with wallpapers, thumbnails, and the login screen):** PNG & APNG (composited per APNG blend/dispose ops), JPEG (baseline & progressive Huffman, any chroma subsampling, restart intervals, greyscale/YCbCr/RGB/CMYK/YCCK), BMP (1–32 bpp, palettes, bit fields, run-length encoding, top-down), WebP (lossy, lossless, alpha, animated; same pixels as libwebp), GIF (87a/89a, interlaced, animated), QOI, TIFF (strips and tiles, 1–16 bits; PackBits, LZW, Deflate, fax Group 3 and 4, JPEG; the first page), ICO and CUR (the largest picture), Netpbm (PBM, PGM, PPM, PAM), SVG and SVGZ, and JPEG XL (modular and VarDCT, animated, container and bare codestream). Specifications: `references/image/README.md`.
- **Refused with message:** Arithmetic-coded, lossless, and 12-bit JPEG; CMYK JPEG XL.
- **Sniffing & safety:** Format comes from magic bytes, not extension. Only regular files are read (FIFOs/devices refused without blocking). JPEG EXIF orientation is applied as a view transform (pixels never rotated in memory).
- **SVG rules:** SVG 1.1 with the parts of SVG 2 and CSS that files use; no scripts or animation. System fonts are read only when a drawing has text (`sans-serif`/`serif`/`monospace` -> DejaVu, Noto, or Liberation); no Arabic or Indic shaping, ligatures, or colour emoji. Pictures embedded as `data:` URLs are drawn; other files and addresses (including absolute paths) are never read. A drawing that needs too much work is refused. Rendered with longer side 2048–4096 px.
- **Size limits:** 256 MB files and 64 MP (256 MiB decoded), shared across all frames of an animation (longer animations show frame 1 only).
- **JPEG DCT scaling:** JPEGs >= 2× the picture area (on the fitting side) decode reduced by 1/2, 1/4, or 1/8 (largest reduction still >= 2× area). Info line keeps native dimensions and 100% means 1 native px per screen px; zooming past reduced size re-decodes at full size (growing the window re-decodes less reduced); Copy copies shown pixels. Baseline uses 1/4–1/64 memory; progressive retains only displayed-frequency coefficients (+1 bit per other coefficient for refinement), cutting an 8000×6000 4:2:0 decode at 1/8 from 152 MB peak to 24 MB.

### Animation, Layout, Zoom & Navigation
- **Animation:** APNG, WebP, GIF, and JXL play with their own frame delays and loop counts (<=10 ms clamped to 100 ms); finished animations stay on the last frame. All frames decode up front (zero decode cost on loop). Next frame schedules only after the current reaches screen (no wakeups when minimized/covered). Auto-plays only when motion is on (not `animations = false`, `--no-animations`, or Power saver); toolbar Play/Pause and `P` always work; turning motion off pauses playback.
- **Toolbar (40px, 44px compact) on `Panel` glass:** Open, Previous, Next, filename + info line (`3 of 12 · 4032 × 3024 · JPEG`, plus frame count for animations), Zoom out, zoom % (click toggles 100% ↔ fit), Zoom in, Rotate left/right, Copy, Play/Pause (animations only), Fullscreen. Compact keeps Open, Previous, Next, name, Rotate right, Play/Pause, Fullscreen.
- **Viewport & states:** Picture centered on `Read` glass; draggable when larger than window (edges never enter viewport). Fullscreen hides toolbar. Empty state: "No picture open", "Open a picture, or drop one here.", Open button. Unreadable file shows why + "Open another picture" (Prev/Next still work). File chooser lists pictures by extension.
- **Zoom & sampling:** Fit never enlarges past 100%; 100% = 1 picture px per screen px (drawing's own size for SVG). Wheel zooms 1.25×/notch around pointer; double-click toggles 100% (at pointer) ↔ fit. Range 1/64–32×. Sampling: box-averaged when shrinking, bilinear up to 3×, sharp pixels beyond. Rotating re-fits.
- **Navigation:** Folder lists on a short-lived thread (never blocks decode or window) in natural case-insensitive order (`IMG_9` before `IMG_10`), wrapping around, skipping hidden files, max 10,000 entries. Horizontal swipe changes pictures when fitted. Opening a folder shows its first picture; dropping a file opens it.

### Keys, Energy & Memory
| Keys | Action |
|---|---|
| `←` `→` (fitted), `PgUp`/`PgDn`, `Backspace`, `Space` | Previous / next |
| `←` `→` `↑` `↓` (larger than window) | Pan |
| `Home` / `End` | First / last picture |
| `+` `−` (or `Ctrl`), `0`/`Ctrl+0`, `1` | Zoom in, out, fit, 100% |
| `R`, `Shift+R` | Rotate right, left |
| `F`, `F11`, `Esc` | Fullscreen, leave fullscreen |
| `P` | Play / pause animation |
| `Ctrl+C` | Copy picture as shown (rotated, current frame) as PNG |
| `Ctrl+O`, `Ctrl+W`, `Ctrl+Q` | Open, close |

- **Idle & threading:** Zero idle timers (only a playing animation's next frame); idle waits on Wayland socket, decode waker, and config inotify. Follows text size, bold text, and reduced transparency. No neighbour preloading; draws straight into damaged area without a scaled copy. Single on-demand decode thread keeps only the latest request (old picture stays on screen until new is ready, briefly two in memory). Copy encodes PNG on a short-lived thread.
- **Memory budget:** Acceptance idle run on 1920×1080 release build: <=20 MB resident excluding window buffers (15.8 MB measured, 8.3 MB picture).

---

## Lattice (Files)

Standard SSD glass titlebar, 4px base grid, 12px window radius, floating bubble layout ([design.md](design.md)).

### Tabs, Toolbar & Drag-and-Drop
- **Tabs:** Browser-style attached tabs (`8px 8px 0 0`) in a frosted strip below the titlebar, always visible in window mode, showing folder/place glyph + `'+'` button (`'X'` appears when >1 tab). Active tab blends into `window page`; inactive uses `hover`. Open via `'+'`, `Ctrl+T`, middle-click folder/Place, or "Open in new tab". Switch via clicks, `Ctrl+Tab`/`Shift+Tab`, `Ctrl+PgUp`/`PgDn`, `Ctrl+1`–`9`. Close via `'X'`, middle-click, `Ctrl+W`. Each tab remembers scroll position, selection, and collapsed groups.
- **Toolbar:** 44px, no divider, on frosted page. Clickable breadcrumb segment pills inside one 32px `window panel` bubble; right-aligned floating New folder button (Grid/List live in background menu).
- **Drag and drop:** Wayland `wl_data_device` (`text/uri-list` + plain-text fallback) across Lattice windows, folders, sidebar Places (including Trash), tabs, Desktop (Trash trashes, folder moves), Onyx (inserts shell-quoted paths), Beryl (opens in tabs), and external Wayland apps. Moves by default; `Ctrl` copies.

### Left Sidebar (Places, Devices & Network)
- **Style:** Flush left under toolbar, completely transparent (full window glass), 1px right border; flat rows (no rest fill, hover fill, selection highlight) with collapsible chevrons.
- **Places:** Home, existing XDG user directories from `~/.config/user-dirs.dirs` (an entry pointing to Home is unset: Desktop, Documents, Downloads, Music, Pictures, Videos, Projects, Templates, Public), Trash, and starred pinned folders.
- **User directory glyphs:** Each directory has its own glyph (display, file lines, download, music, image, film, code, layer group, share nodes)—replaces folder in Places/List, drawn at 40% on the folder body in Grid (`on accent`) and Desktop (`window` on `text` folder).
- **Devices (shown when present):** Removable/non-system drives via UDisks2 (label, or model + size; "(locked)" for LUKS) and MTP phones (`jmtpfs`, `simple-mtpfs`, or Android File Transfer). Event-driven via UDisks2 signals and USB hot-plug—no polling; signals arriving mid-read coalesce into one extra read. Click mounts (prompting password for LUKS) and opens; eject unmounts, re-locks, and powers off/ejects.
- **Network:** Connected shares (each with eject) + **Connect to server…** (`sftp://`, `smb://`, `davs://`, `ftp://`, or bare host for SFTP). Per-share FUSE mount under `$XDG_RUNTIME_DIR/crystal/mounts` (no session daemon):
  - **SFTP (`sshfs`):** First connect to a host absent from ssh's `UserKnownHostsFile`/`GlobalKnownHostsFile` (resolved via `ssh -G` with 5s timeout, always reaped; OpenSSH defaults on failure) asks **Trust this server?** with fingerprints (`ssh-keyscan` + `ssh-keygen -l`), appends to the first `UserKnownHostsFile` (`~/.ssh/known_hosts`), and runs `sshfs` with `StrictHostKeyChecking=yes`.
  - **SMB, WebDAV & FTP (`rclone mount`):** Disk-cached writes; tries without password, then prompts; passes obscured password via a user-only config file in `$XDG_RUNTIME_DIR/crystal/rclone` (never env/argv), deleted once mounted (orphans swept after 5 min). WebDAV verifies auth by reading the top folder after mount and unmounts on failure. Falls back to GVFS (`gio mount`) if `sshfs`/`rclone` are absent.
  - **Concurrency:** Drive and share jobs run serially on one helper thread (queue max 4; beyond that, status asks the user to wait).

### Main Area, Grid/List & Thumbnails
- **Bubble & grouping:** `window page` (55–60% frosted) containing one `window panel` card (14px radius, 1px `edge` ring, 6–8px padding) with auto-hiding glass scrollbars. Default Grid view splits into two sub-groups—Folders then Files—in natural case-insensitive order (`file2` before `file10`), never split by extension; empty sub-groups are hidden.
- **Sub-group header:** 30px row with 12px chevron (down open, right closed), semibold name, `text 2` count ("Folders (4)"), and 1px `edge` rule. Collapse state remembered per window.
- **Items:** Flat at rest (4px gap); hover uses `hover` fill with 12px radius (no scale animation); selected uses faint `accent` fill + 1px `accent` 50% ring. List view shows icon, name, date modified, and kind.
- **Thumbnails:** 48px with 6px corners for images, videos, documents, and audio cover art via `~/.cache/thumbnails` (dirs `0700`, files `0600`). Missing thumbnails build on one background thread (visible first, then nearest): PNGs scaled by Lattice, others by installed thumbnailers (10s limit) inside `bubblewrap` (no network, no home, read-only `/usr`, single input, empty `/tmp`, memory/CPU/file-size limits). Without working `bubblewrap`: resource limits + empty env + no network where kernel allows, and thumbnailers are disabled for Downloads, Trash, cache, other disks, removable media, network mounts, and outside home. Failures are cached; max 128 decoded thumbnails remain in memory for the current folder (LRU eviction on scroll; off-screen jobs dropped).

### Desktop Mode
- Borderless transparent full-screen Lattice pinned just above wallpaper showing Trash and `~/Desktop`, supporting D&D and lasso selection.
- **Clicks:** Click selects, drag moves selection; double-click within Refract › Mouse & Touchpad double-click time opens (folders in Lattice; programs run as below; non-executable files other than AppImage/launcher/Flatpakref never run; phone single-tap opens).
- **Placement:** Hybrid **Free** (default) vs **Snap to Grid** (Refract or desktop menu):
  - *Free:* unplaced icons fill grid; dropping on a grid icon/Trash moves it into grid order; dropping on empty space places freely.
  - *Ordered grid (Snap to Grid):* column-by-column, Trash first; dropping shifts subsequent icons, switches Sort to Custom, and adds "Move earlier"/"Move later".
  - Persisted in `$XDG_STATE_HOME/crystal/desktop-layout` (max 1024 each, by filename; written only on move/sort change; missing files pruned).
- **Desktop menu additions:** Icon size (Large, Medium, Small), Show desktop icons, Sort by (Name, Date modified, Custom).

### Context Menus, File Operations & Programs
Uses Crystal's shared context menu / phone action sheet ([design.md](design.md)):
- **File/folder menu:** Icon strip (not repeated): Cut, Copy, Rename, Delete. Rows: Open · Open in new window (folders) · Open in new tab (folders in window) · Open with ▸ (Beryl/Onyx files; Lattice/Onyx folders) · Extract here (archives) · Compress… · Copy path · Add/Remove Places (folders) · Pin/Unpin taskbar (programs) · Properties. In Trash: Restore · Delete forever · Properties.
- **Background menu:** View ▸ (Grid, List, Show hidden files) · Sort by ▸ (Name, Date modified) · New ▸ (Folder, Text file) · Paste · Empty Trash (in Trash) · Open terminal here · Properties.
- **Clipboard & rename:** Single-item Cut/Copy (cut item drawn at 50%); Paste makes unique names (`notes (2).txt`) and keeps permissions; cross-disk move keeps dates and deletes source only after write completes. Rename is inline, selecting up to extension (`Enter`/blur saves, `Esc` cancels); new folders/files start in rename.
- **Async operations:** Copy/move/trash/restore/delete run on a background thread (queue max 16) with a progress card (**Stop** removes unfinished copy, move keeps source; **Hide** via `Esc`/outside click moves progress % to status line).
- **Async folder reads:** Helper thread reads directory and sets up watch; window waits 150ms then shows "Waiting for the folder…" (immediate failure leaves window put; max 4 stuck reads, beyond says "is not responding").
- **Trash:** Freedesktop.org per-disk Trash (home Trash; `.Trash/$uid` or `.Trash-$uid` on other disks so USB trashing never copies to home; unwritable disks say so). Trash view and Empty Trash aggregate mounted disks (never network mounts). Delete forever / Empty Trash confirm (`Enter` deletes, `Esc` cancels).
- **Archives:** **Compress…** writes ZIP (DEFLATE, stores already-compressed) and tar.gz built-in, plus tar.zst/tar.xz/7z via `bsdtar` (progress + Cancel). **Extract here** unpacks into a named subfolder: built-in ZIP/tar/tar.gz (verifying every CRC); tar.zst/tar.xz/tar.bz2/7z/RAR/ISO/ZIP64/encrypted ZIP via `bsdtar` or 7-Zip. Rejects absolute paths, `..`, links, devices, and stops before exceeding free space.
- **Programs (`crystal_ui::runner`, shared with taskbar):** Priority: configured `config.json` `runners` by extension -> AppImage (ELF with `.AppImage` or `AI` magic; gains `+x` on run) -> native ELF with `+x`. AppImages, `.desktop`, `.flatpakref`, and configured runners (unless `"confirm": false`) prompt "Run “name”?" showing the command (control/bidi-override chars as `?`); root-owned `/usr/share/applications` runs without asking. Confirmed files persist in `$XDG_DATA_HOME/crystal/trusted-apps` (max 256; edits re-prompt). Programs start in their own folder. Pin adds to `taskbar_pins`; `crystal-lattice --run <file>` opens folder and runs (used by shell for unconfirmed pins).
- **Hidden files & shortcuts:** `preferences.show_hidden_files` persisted in `config.json` (View menu, `Ctrl+H`, or Properties). Keys: `Enter` open, `F2` rename, `Delete` Trash, `Ctrl+H` hidden files, `Ctrl+C`/`X`/`V` copy/cut/paste, `Ctrl+Shift+N` new folder, `Ctrl+Shift+C` copy path, `Alt+Enter` Properties.

### Phone
Places sidebar becomes a **drawer** opened via toolbar `bars` button or right-swipe from left edge: slides in over 220ms, `min(280px, 80%)` wide, glass with 18px right corners, right shadow, 28% black scrim; 44px rows at 15px. Tap opens place and closes drawer; tapping scrim/button dismisses. Single-tap opens items, long-press opens action sheet. Desktop icons show only on the home screen.

---

## Refract (Settings)

### Layout & Behavior
- **macOS System Settings layout:** 220px scrollable sidebar on full window glass + 1px `edge` divider; 44px toolbar (no divider) with 28px back/forward history buttons and 15px semibold title; `window page` body centered max 640px wide (24px side padding); `window panel` group bubbles (14px radius, 1px `edge` ring, 18px apart); 44px rows (9×14px padding, 1px `edge` dividers; large controls sit below label); 11.5px `text 2` footnotes (6px from bubble left, max 64ch); optional top heroes.
- **Sidebar:** 30px search field (8px radius, `hover` fill; filters by name and keywords like "tiling" -> Desktop & Windows, "dark" -> Appearance/Wallpaper; `Enter` opens first match); 34px avatar account card ("Local account"); 30px category rows (15px coloured Font Awesome glyph, no tile; `accent`/`on accent` when selected) in groups 10px apart. Startup apps live in Quartz (`crystal-quartz`), not Refract.
- **Instant apply:** No Apply button. Changes write to Crystal's config (shells reload via inotify) and stay in sync with Quick Settings (Wi-Fi, Bluetooth, volume, brightness, DND, Power saver) and taskbar (window layout).
- **Phone (iOS Settings layout):** List page with 32px bold "Settings", 36px search, 48px-avatar account bubble, and grouped bubbles (46px rows, 17px coloured glyph, 15px label, `text 3` chevron). Detail page has a 44px bar with accent "‹ Settings" back button, centered 16px semibold title, 16px side padding, and 2-column grids. Deep-links from Quick Settings/notifications open detail pages directly; desktop back/forward history is unused.

### Sidebar Categories
| Group | Categories (Icon, Colour) |
|---|---|
| **Connect** | Wi-Fi (`wifi`, blue) · Bluetooth (`bluetooth`, blue) · Network (`globe`, jade) |
| **Alerts** | Notifications (`bell`, red) · Sound (`speaker`, rose) |
| **Look** | Appearance (`half-filled circle`, `text`) · Desktop & Windows (`columns`, `text`) · Wallpaper (`picture`, cyan) · Displays (`monitor`, blue) · Accessibility (`universal access`, blue) |
| **Power** | Battery (`battery`, green) · Storage (`hard drive`, `text 2`) |
| **Input** | Keyboard (`keyboard`, `text 2`) · Mouse & Touchpad (`mouse`, `text 2`) · Printers & Scanners (`printer`, `text 2`) |
| **People** | Users & Accounts (`two people`, violet) · Privacy & Security (`shield`, blue) |
| **System** | Date & Time (`clock`, `text 2`) · Language & Region (`language`, blue) · Default Apps (`grid`, `text 2`) · Software Update (`arrows`, `text 2`) · About (`info`, `text 2`) |

### Page Specifications
- **Wi-Fi:** Switch; current network ("Connected · Wi-Fi 6 · Secured"); nearby list (4-step signal, Saved/band, lock; WPA2/3 password; WPA-Enterprise with user/pass/server domain/PEAP or TTLS, system CA + domain verification, and "Don't check the server" warning switch); Other network… (WPA2/WPA3/Enterprise/None); Ask to join; Known count. Scans only while page or Quick Settings is open.
- **Bluetooth:** Switch (discoverable as "crystal" only while page open); Devices list (round glyph, kind, "Connected · battery 72%" / "Not connected", click toggles).
- **Network:** Airplane mode, Ethernet, Connection, Metered connection, Host name, IP address.
  - *VPN:* Saved list, Remove, switch, Add VPN… (WireGuard `.conf`, OpenVPN `.ovpn`, Cisco `.pcf`), credential prompt; Quick Settings toggles last VPN.
  - *Hotspot:* Switch, Network name, Password + Change…, QR code while running (first-time host name + random 12-char password; shares wired/mobile, refuses if Wi-Fi off/is uplink/no internet, auto-stops on uplink loss).
  - *Proxy:* Off / Manual (Web, Secure web, SOCKS, Bypass default `localhost,127.0.0.0/8,::1`) / Automatic (PAC URL or empty for WPAD); applies to new apps + ProxyResolver portal.
- **Notifications:** DND, Turn on automatically (schedule), Show previews (Always/When unlocked/Never), Banner time (3/5/8s, `banner_seconds`), Per-app Allow switches (`muted_apps`, dropped without waking shell), Grouping (by app), History (50 newest), Test notification.
- **Sound:** Output volume, Mute, Balance ("Centre", "20% left"), Output device; Input device/volume/mute + Input level **Test** meter (runs only while testing); Apps (up to 8 playing streams); Profiles (up to 4 multi-profile cards); Alert sound (Crystal/Chime/Pop/None), Volume feedback, Mono audio.
- **Appearance:** "Adaptive", Wallpaper brightness gauge (45–55% switch band), Accent swatches, Frosted glass, Motion.
- **Desktop & Windows:** Tiling/Floating cards, Workspaces, Gaps, Snap to screen edges, Jelly windows (`jelly_windows`, off by default; disabled when `animations = false` or Power saver), Restore windows (`session_restore`), Desktop icon snapping (phones show only "Window layout: Full screen" & "Workspaces: Off on phones").
  - *Hot corners:* 4 corners (Off/Overview/Start/Quick Settings/Notifications/Show desktop/Lock).
  - *Window rules:* Matched on `app_id` and/or `xdg_toplevel_tag_v1` (workspace, floating/tiled, always-on-top, PiP, opacity).
  - *X11 apps:* `xwayland` (on by default, Linux only, absent on LunaOS; holds sockets and lazy-starts `xwayland-satellite` on first X11 client; applies next sign-in; `--no-xwayland` overrides).
- **Wallpaper:** Hero (active wallpaper + resulting look), 6 built-ins (Aurora, Midnight, Dusk, Ember, Snow, Nebula — the 5 procedural gradients render natively on Vulkan at physical output resolution with smoothstep falloffs, Display-P3 wide gamut, and bounded HDR core radiance in HDR mode; Nebula adds dark-cloud debanding, Display-P3 teal enrichment, and HDR starlight highlights; CPU previews/software fallback use smoothstep + interleaved gradient noise), Browse… file chooser (PNG/JPEG/BMP). **Scheduled wallpapers:** master switch, rules (seasons, holidays with duration selector Day/Week/Month/Month until day after, custom date ranges, time-of-day windows), auto-match from Pictures; priority: time-of-day > holiday/custom > season; evaluated on shell's minute clock (zero extra wakeups).
- **Displays:** Brightness, Night light (Warmth, Sunset–sunrise via tz coords / Custom From–To / Manual; display-applied, zero idle cost), HDR (when EDID accepts HDR10; needs Automatic renderer, switches immediately) + SDR content brightness (120/160/203/250/300 cd/m²), Color profile (ICC / None sRGB), Resolution, Scale, Refresh rate (60/120 Hz), Turn off screen, Rendering (`renderer`: Automatic Vulkan / Software CPU + SHM + `LIBGL_ALWAYS_SOFTWARE=1`, applies next sign-in). With more than one screen, Arrangement comes first: each screen a numbered tile at its place (the main one is 1), dragged (or selected with `1`–`9` and moved with `Shift+Arrows`) to where it stands on the desk; the selected screen's name, resolution and refresh, **Make this my main display** (`main_display`; the main one says so instead), Scale (`display_scale:<connector>`; plain `display_scale` for a main screen without its own), active scale, and HDR (`hdr:<connector>` / `hdr` likewise, when its EDID accepts PQ) replace the single-screen Resolution and Scale rows. Screens come from `wl_output` + `xdg_output` (`App::on_outputs`).
- **Accessibility:**
  - *Vision:* Text size (100/115/130/160/200%; taskbar & phone strip cap at 130%; >130% reduces Start/Quick Settings columns), Bold text, Increase contrast (solid surfaces incl. Onyx, Settings portal), Magnifier (Off/Full/Lens, 1.5×–8×, `Super+=`/`-`), Colour filter (Off/Greyscale/Inverted/Greyscale inverted/red-, green-, blue-weak; [design.md](design.md)), Reduce transparency/motion, Pointer size, Flash screen for alerts.
  - *Screen reader:* `accessibility.screen_reader` -> `crystal-reader`, `Super+Ctrl+Enter`; `reader_rate` (Slowest–Fastest), `reader_voice` (Default/Female/Male), `reader_echo` (Characters/Words/Both/Off), `reader_hints` (Speak hints); VoiceOver-style cursor ring, rotor, item chooser, screen curtain, and touch gestures ([accessibility.md](accessibility.md)).
  - *AI connection:* `assistant.enabled` ("Let AI assistants ask for access") and `assistant.act` ("Let them control apps") for `crystal-agent` (MCP over the accessibility tree, per-session consent, taskbar robot revoke; [accessibility.md](accessibility.md)).
  - *Motor:* Sticky keys (2nd tap locks Shift/Ctrl/Left Alt; Super & Right Alt release on 2nd tap), Slow/Bounce keys (Off/0.2/0.5/1/1.5s), Mouse keys (numpad w/ Num Lock off: move, `5` click, `+` double-click, `0` hold, `.` release, `/`/`*`/`-` button select), Dwell click (Off/0.5/1/1.5/2s). Aids run in DRM backend before XKB (timers only while key held or dwell pending; nested follows host).
- **Battery:** Hero (glyph, %, time left), Power saver + auto threshold (10/15/20%/Never), Health, Limit charging to 80%, 24h Usage by app (incl. Crystal desktop), Wakeups when idle, Clock, Power mode (`power-profiles-daemon`/TuneD), Lid closed on battery / plugged in (Sleep, Sleep then hibernate + Hibernate after 30m–3h, Hibernate, Lock, Shut down, Do nothing; systemd or elogind `logind.conf.d`/`sleep.conf.d` drop-ins via `crystal-admin` + Polkit).
- **Storage:** Hero (used/free segmented bar: Apps, Documents, Pictures, System), category rows, Trash (Empty), Temporary files (Clean).
- **Keyboard:** Layout, repeat rate/delay, Caps Lock (Caps Lock/Escape/Control), Right Alt as Super (`right_alt_super`: Automatic [only when layout lacks AltGr]/Always/Never), Input method (`input_method`: Automatic/Fcitx5/IBus/None, In use, Open… -> `fcitx5-configtool`/`ibus-setup`), Shortcuts editor (Desktop & Shell, Applications, Windows; live conflict detection + Replace, `"off"`/`"default"`, Reset all).
- **Mouse & Touchpad:** Pointer speed, Natural scrolling, Double-click speed (`double_click`: 1000–200 ms, default 600 ms, live), Tap to click, Two-finger click, Three-finger swipe.
- **Printers & Scanners:** CUPS printers (state, Default, model; Make default, Test page, Pause/Resume, Remove, Refresh, Add printer… driverless IPP Everywhere; privileged ops via `cups-pk-helper` + Polkit); Print queue (Cancel; live via IPP subscription + CUPS D-Bus notifier, no polling); Scanners (SANE, saves PNG to Pictures).
- **Users & Accounts:** Hero (avatar/initial, name, role), Picture (PNG, also login screen), Password, Auto-login (needs Crystal login manager), Other users (Password, Make admin/standard, Remove — files kept; Add user… via `pkexec crystal-admin` + shell Polkit), Fingerprint (`fprintd`: Add finger… with progress/Cancel, Remove all; login/unlock/Polkit).
- **Privacy & Security:** Screen lock delay, Require password after sleep, Firewall, Disk encryption (LUKS2 system/home/swap) + Disk password (Polkit), Thunderbolt (`boltd`: Allow/Forget + shell notification), Location/Camera/Microphone per-app allow/deny/Forget (shell is GeoClue agent; first request refused, listed, notified), Search files in Start (File names / Names and contents / Off), Share diagnostics (off by default).
- **Date & Time:** Auto time, Auto time zone (GeoClue once per network change; 0.1° fix also drives Night Light), Time zone, 24-hour time, First day of week. Clock never shows seconds (avoids 1 Hz wakeups).
- **Language & Region:** Language, Region, Formats (live example), Check spelling.
- **Default Apps:** Terminal, Files, Text editor, Web browser; Images, PDF, Video, Music, Mail, Calendar, Calculator (installed select or Flathub "Get *App*": Loupe, Papers, Showtime, Decibels, Thunderbird, GNOME Calendar, GNOME Calculator; user install + default). Writes `mimeapps.list` only for MIME types the app's `.desktop` lists.
- **Software Update:** Hero (version, size, Restart now, Last checked); Updates (Update now: system via root helper, AUR in Onyx, Flatpak via `flatpak`; Terminal; per-row `current → new` + source; individual Update for Flatpaks); Installed packages (search by name/ID, double-Esc leaves; source filter; Uninstall — Flatpak removes unused runtimes, keeps `~/.var/app`; Bazaar only for discovery/install); Firmware (`fwupd`/`fwupdmgr`); Auto updates & Metered (daily check batched with other network work).
  - *Image-based systems (Crystal Linux, rpm-ostree):* Read-only installed list without Uninstall. Crystal Linux (`/usr/lib/crystal-linux/crystal-update-run`) shows a **System image** section with running/pending image versions from `systemd-sysupdate list`, the last `crystal-update` run status/time, and a **Restart now** action when an update is staged; compares `/usr/lib/crystal-linux/packages` against Arch repos in `~/.cache/crystal/image-repos` (`pacman -Sl`, no root) and runs `crystal-update` (staged `/var/lib/crystal-linux/staged`); rpm-ostree uses `rpm-ostree upgrade --check` / `upgrade`.
- **About:** Hero (Crystal logo, name, version, OS); **Hardware** (read **on demand** on a background thread when opened, dropped on leave, zero idle wakeups): DMI model, motherboard, BIOS/UEFI firmware + boot mode, CPU model/cores/threads/max freq, RAM total/used, swap, DRM GPUs (PCI name, driver, VRAM), connected DRM displays (EDID name, native res), physical block devices (fallback root volume). **System:** device name, `/etc/os-release`, arch, kernel, desktop/Wayland/renderer, uptime, System report (Refresh, Copy). Licence & Font Awesome Free attribution.

### Shared File Chooser (`widgets::file_chooser`)
Used by Wallpaper Browse…, Beryl, Opal, and the shell's FileChooser portal:
- Modal card over window (full window when compact) with Places (Home, XDG dirs, Computer), breadcrumb + parent button, folders then filtered files (any format `crystal-image` reads for wallpapers; PNG for profile pictures), and a desktop preview (max 440×280 px; Wallpaper hero thumbnail held only while page is open).
- Starts in current wallpaper's folder -> Pictures -> Home; undecodable pictures cannot be chosen. Accept enables on file selection (or non-empty name for portal save, always for folders).
- Keys: arrows, `PgUp`/`PgDn`, `Home`/`End`, type-ahead (1s prefix match; repeated single letter cycles), `Backspace`/`Alt+Up` parent, `Ctrl+H` hidden files, `Esc` cancel. Directories are read once on entry and never watched (zero wakeups).

### Native Backend Coverage
Refract shows live data where a backend exists and marks missing values unavailable (per-app battery usage, permission history, update progress, refresh rate switching, account admin, firewall/encryption/permission records, system locale, and Mono audio are saved-only or omitted/unavailable).

| Area | Backend & Key Mechanics |
|---|---|
| **Wi-Fi** | NetworkManager D-Bus: lifts soft rfkill, scans on open, joins saved/secured (masked prompt)/hidden, disconnects/forgets. Quick Settings & tray watch only NM manager (no AP chatter). |
| **Bluetooth** | BlueZ D-Bus: lifts soft rfkill, enables discovery/discoverability only while page open, pairs via `KeyboardDisplay` `org.bluez.Agent1`, trusts/connects/removes. Quick Settings & tray watch only adapter. |
| **Network, VPN & Hotspot** | `rfkill` (Airplane), netlink (Ethernet/primary/host/IP). NM `vpn`/`wireguard` & `802-11-wireless` `ap` profile `Hotspot` (WPA2-PSK CCMP 2.4 GHz, `ipv4.method shared`): `ActivateConnection`/`DeactivateConnection`, `StateChanged`, `nmcli connection import` (short-lived thread), `GetSecrets`/`Update` (`password-flags` 0 on `NO_SECRETS`/`LOGIN_FAILED`), `GetSettings` on hotspot edits; shell deactivates hotspot on uplink loss; `crystal-ui` QR encoder (`WIFI:T:WPA;S:…;P:…;;`, also `nopass`/`WEP`/`H:true`). |
| **Proxy** | `proxy`/`proxy_http`/`proxy_https`/`proxy_socks`/`proxy_ignore`/`proxy_pac` -> shell exports `http_proxy`/`https_proxy`/`ftp_proxy`/`all_proxy`/`no_proxy` (both cases) or `PX_FORCE_CONFIG=pac+URL` (`wpad://` when empty) to children, systemd, and D-Bus activation env, restarting `xdg-desktop-portal.service` on change (Off leaves env untouched). |
| **Sound** | PulseAudio / PipeWire-Pulse mixer live (no `config.json` writes; cards re-read only on card events via separate protocol-29 connection); native PipeWire sets card sink/source volume/mute via active `Route` (`save`) for per-port WirePlumber persistence, streams/virtual via `Props`; preserves channel balance, applies live on drag. Mic test: 25 Hz peak-detect stream active only during test. Alerts (`alert_sound`, `volume_feedback`): shell synthesizes and uploads once to server sample cache. |
| **Displays & Battery** | DRM panel mode & per-display EDID/HDR probing, live multi-display arrangement/scaling/HDR via `wl_output` + `zxdg_output_v1` (`main_display`, `display_position:<connector>`, `display_scale:<connector>`, `hdr:<connector>`); sysfs backlight or `systemd-logind` `SetBrightness`; compositor idle screen-off timeout. Battery: power-supply uevents (charge, time, health, udev-writable charge limit) + power saver prefs. |
| **Date, Input & Storage** | `systemd-timedated` (interactive Polkit) + live 12/24h clock. Keyboard/Mouse/Layout persist in `crystal-config` -> live in `crystal-comp` (layout via trusted shell). Storage: immediate `statvfs` + `/proc/mounts`, 2h cache in `$XDG_STATE_HOME/crystal/storage-scan.cache`, bounded background rescan waking UI once via `Waker` (zero idle wakeups). |
| **Software Update** | Detects `pacman`/`checkupdates`/`paru`/`yay`, `apt`, `dnf`, `flatpak`; streams progress via `pkexec` (fallback `crystal-onyx` for interactive auth/AUR), rescans after. Flatpak checks per-install, per-enabled-remote (`flatpak remote-ls --updates --user|--system REMOTE`) so unreachable remotes are isolated and named; excludes `flatpak mask` refs. |
