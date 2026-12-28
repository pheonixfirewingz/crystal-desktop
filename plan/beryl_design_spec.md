# Beryl (Notes) — Design Specification

Beryl is a Notepad++-style tabbed text and notes editor.

## Layout

- The standard 30px title bar, titled `file — Beryl`.
- A compact glass toolbar and an attached tab bar: `new 1`, `new 2`, and
  open files, with `+` and close buttons.
- A collapsible files sidebar: 228px on the desktop, a full-width toggle
  on phones.
- An inline find and replace bar.
- The editor on the reading layer, with optional line numbers. Geist at
  13.5px with 1.6 line height, soft wrapping, double-click word selection,
  and highlighted search matches.
- A 26px status bar: saved or scratchpad state, cursor line and column,
  line and character counts, size, and the UTF-8 encoding.
- On phones the editor fills the app area, with no title bar.

## Starting and closing

- Started without a file, Beryl restores the previous session: open files
  and unsaved scratchpad buffers, stored under
  `$XDG_STATE_HOME/crystal/beryl-session/` (with the pinned and recent
  lists in `beryl.json` beside it, kept out of the configuration
  directory so saving them wakes no other process; older copies in
  `$XDG_CONFIG_HOME/crystal/` move there once). Without one it opens
  `~/notes.txt` if present, or else an unsaved `new 1` scratchpad tab, ready
  to type, with no file on disk.
- Closing or deleting the last tab opens a fresh `new 1` scratchpad tab.
- Closing the window saves dirty files and keeps unsaved scratch tabs.

## Shortcuts

| Keys | Action |
|---|---|
| Ctrl+N, Ctrl+T | New scratch tab |
| Ctrl+O | Open a file with the file chooser, in a tab |
| Ctrl+W | Close the find bar, else the tab |
| Ctrl+Tab, Ctrl+Shift+Tab | Next and previous tab (also Ctrl+PageDown, Ctrl+PageUp) |
| Ctrl+S | Save (Save As for a scratch tab), with a "Note saved" notification |
| Ctrl+Shift+S | Save As |
| Ctrl+F, Ctrl+H | Find, Find and Replace (F3 and Shift+F3 move between matches) |
| Ctrl+G | Go to line |
| Ctrl+D | Duplicate the line or selection |
| Ctrl+B | Show or hide the files sidebar |
| Ctrl+L | Toggle a Markdown checklist item (`- [ ]`, `- [x]`) |
| Ctrl+Shift+D | Insert today's date |
| F2 | Rename the file |

## Saving

- Edits save silently a second after the last keystroke (5 seconds in
  power saver).
- Save As onto a file that exists asks first ("Replace “name”?", with
  Cancel back to the name and Replace).
- A file another program changed since Beryl read or wrote it (its size
  or modification time differ) is never written over silently: autosave
  stops with an error, and Save asks ("“name” changed on disk": Replace,
  or Cancel and use Save As to keep both).
- One Beryl process owns the session, through an exclusive lock on
  `beryl-session/lock`. A second window opened without a file keeps its
  drafts only in memory and says so.
- A scratch buffer counts as saved only once the session index that lists
  it is written. If that write fails, Beryl shows the error and retries
  every 30 seconds. It quits only on a second close while that warning is
  still shown and no tab's text has changed.
- Each new scratch tab reserves its backup file exclusively. A tab that
  cannot reserve one is never written or listed until a later write
  reserves it.
- A closed tab's backup is removed once an index without it is written, or
  on the next launch. The one exception is overflow: past 256 pending
  removals while writes keep failing, the oldest backup is removed at once,
  even though the last written index may still list it.

## Budgets

- Notes are limited to 1 MiB.
- Undo and redo share up to 100 edit deltas and 2 MiB of payload, so
  repeated whole-document replacements cannot exhaust memory.
- A focused caret stops blinking after 10 seconds without input, and stays
  steady while motion is off or power saver is on.
