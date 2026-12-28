//! Bounded VT/ANSI terminal state machine with compact 10,000-line
//! scrollback, per-row change versions, selection extraction, and search.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// Maximum retained scrollback lines per terminal tab.
pub const MAX_SCROLLBACK: usize = 10_000;

/// Maximum unique OSC 8 hyperlinks interned per terminal tab.
const MAX_HYPERLINKS: usize = 4096;
/// Maximum byte length of a single OSC 8 URI.
const MAX_HYPERLINK_LEN: usize = 2048;

pub const ATTR_BOLD: u8 = 1 << 0;
pub const ATTR_INVERSE: u8 = 1 << 1;
pub const ATTR_DIM: u8 = 1 << 2;
pub const ATTR_UNDERLINE: u8 = 1 << 3;
pub const ATTR_STRIKE: u8 = 1 << 4;
pub const ATTR_HIDDEN: u8 = 1 << 5;
pub const ATTR_ITALIC: u8 = 1 << 6;

/// Fills the cell after a double-width character.
pub const WIDE_SPACER: char = '\0';

/// Longest OSC payload kept (OSC 52 clipboard text is base64).
const OSC_LIMIT: usize = 128 * 1024;
/// Pending replies to the application, bounded against query floods.
const RESPONSE_LIMIT: usize = 4096;

/// Compact 4-byte terminal color: adaptive default, xterm-256 index, or 24-bit RGB.
///
/// Encoding:
/// - `0x00_000000`: Default (adaptive theme foreground/background)
/// - `0x01_0000XX`: Indexed 0..=255
/// - `0x02_RRGGBB`: 24-bit truecolor RGB
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TermColor(u32);

impl TermColor {
    pub const DEFAULT: Self = Self(0);

    pub const fn indexed(index: u8) -> Self {
        Self(0x0100_0000 | (index as u32))
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(0x0200_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    pub const fn is_default(self) -> bool {
        self.0 == 0
    }

    /// Resolves to an opaque `0xAARRGGBB` pixel color, or `None` for [`Self::DEFAULT`].
    pub fn resolve(self, ansi16: &[u32; 16]) -> Option<u32> {
        match self.0 >> 24 {
            0 => None,
            1 => {
                let idx = (self.0 & 0xff) as u8;
                if idx < 16 {
                    Some(ansi16[idx as usize])
                } else if idx >= 232 {
                    let level = (idx - 232) * 10 + 8;
                    Some(
                        0xff00_0000
                            | ((level as u32) << 16)
                            | ((level as u32) << 8)
                            | (level as u32),
                    )
                } else {
                    let c = idx - 16;
                    let r = c / 36;
                    let g = (c % 36) / 6;
                    let b = c % 6;
                    let to_u8 = |v: u8| if v == 0 { 0u32 } else { u32::from(v) * 40 + 55 };
                    Some(0xff00_0000 | (to_u8(r) << 16) | (to_u8(g) << 8) | to_u8(b))
                }
            }
            _ => Some(0xff00_0000 | (self.0 & 0x00ff_ffff)),
        }
    }
}

/// DECSCUSR cursor shape. Blinking variants draw steady: an idle terminal
/// makes no wakeups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

/// Single terminal character cell (16 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub character: char,
    pub fg: TermColor,
    pub bg: TermColor,
    pub hyperlink: u16,
    pub attrs: u8,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            character: ' ',
            fg: TermColor::DEFAULT,
            bg: TermColor::DEFAULT,
            hyperlink: 0,
            attrs: 0,
        }
    }
}

/// Compact representation of a line pushed into scrollback: plain default-styled
/// ASCII lines take 1 byte per column; styled or non-ASCII lines store cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScrollLine {
    Ascii(Box<[u8]>),
    Styled(Box<[Cell]>),
}

impl ScrollLine {
    pub fn from_cells(cells: &[Cell]) -> Self {
        let len = cells
            .iter()
            .rposition(|&c| c != Cell::default())
            .map_or(0, |idx| idx + 1);
        let trimmed = &cells[..len];
        let plain_ascii = trimmed.iter().all(|c| {
            c.fg.is_default()
                && c.bg.is_default()
                && c.hyperlink == 0
                && c.attrs == 0
                && c.character.is_ascii()
                && (c.character as u32) >= 0x20
        });
        if plain_ascii {
            Self::Ascii(
                trimmed
                    .iter()
                    .map(|c| c.character as u8)
                    .collect::<Vec<u8>>()
                    .into_boxed_slice(),
            )
        } else {
            Self::Styled(trimmed.to_vec().into_boxed_slice())
        }
    }

    pub fn to_cells_vec(&self) -> Vec<Cell> {
        match self {
            Self::Ascii(bytes) => bytes
                .iter()
                .map(|&b| Cell {
                    character: b as char,
                    ..Cell::default()
                })
                .collect(),
            Self::Styled(cells) => cells.to_vec(),
        }
    }

    pub fn cell_at(&self, col: usize) -> Cell {
        match self {
            Self::Ascii(bytes) => bytes.get(col).map_or_else(Cell::default, |&b| Cell {
                character: b as char,
                ..Cell::default()
            }),
            Self::Styled(cells) => cells.get(col).copied().unwrap_or_default(),
        }
    }

    pub fn len_trimmed(&self) -> usize {
        match self {
            Self::Ascii(bytes) => bytes.len(),
            Self::Styled(cells) => cells.len(),
        }
    }

    pub fn push_text_trimmed(&self, max_cols: usize, out: &mut String) {
        let take = self.len_trimmed().min(max_cols);
        match self {
            Self::Ascii(bytes) => {
                for &b in &bytes[..take] {
                    out.push(b as char);
                }
            }
            Self::Styled(cells) => {
                for cell in &cells[..take] {
                    out.push(cell.character);
                }
            }
        }
    }
}

/// Shared row backing handed directly to [`crate::grid::TerminalGrid`].
#[derive(Clone, Debug)]
pub enum RowCells {
    Screen(Arc<Vec<Cell>>),
    Scroll(Arc<ScrollLine>),
}

impl RowCells {
    pub fn cell_at(&self, col: usize) -> Cell {
        match self {
            Self::Screen(cells) => cells.get(col).copied().unwrap_or_default(),
            Self::Scroll(line) => line.cell_at(col),
        }
    }
}

/// Snapshot of one visible row in the terminal viewport.
#[derive(Clone, Debug)]
pub struct VisibleRow {
    pub abs_line: u64,
    pub version: u64,
    pub cells: RowCells,
}

#[derive(Clone, Debug)]
struct ScrollEntry {
    id: u64,
    line: Arc<ScrollLine>,
    wrapped: bool,
}

#[derive(Clone, Debug)]
struct ScreenRow {
    cells: Arc<Vec<Cell>>,
    version: u64,
    wrapped: bool,
}

impl ScreenRow {
    fn blank(columns: usize, version: u64) -> Self {
        Self::filled(columns, version, Cell::default())
    }

    fn filled(columns: usize, version: u64, cell: Cell) -> Self {
        Self {
            cells: Arc::new(vec![cell; columns]),
            version,
            wrapped: false,
        }
    }
}

/// Cursor state saved by DECSC (`ESC 7`, `CSI s`).
#[derive(Clone, Copy, Debug)]
struct SavedCursor {
    cursor: (usize, usize),
    style: Cell,
    line_drawing: bool,
}

#[derive(Clone, Debug)]
struct SavedScreen {
    lines: Vec<ScreenRow>,
    /// The size `lines` and the scrollback were wrapped at: they are
    /// reflowed only when the primary screen comes back.
    size: (usize, usize),
    cursor: (usize, usize),
    style: Cell,
}

enum ParseState {
    Ground,
    Escape,
    /// Charset designation; `true` when it targets G0.
    Charset(bool),
    Csi {
        buf: [u8; 64],
        len: u8,
    },
    Osc(Vec<u8>),
    OscEsc(Vec<u8>),
    /// DCS, APC, PM, SOS, or an oversized OSC: swallowed up to ST or BEL.
    Ignore {
        escape: bool,
    },
}

/// One search hit in `(abs_line, start_col, end_col_exclusive)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub abs_line: u64,
    pub start_col: usize,
    pub end_col: usize,
}

/// Per-tab terminal state machine with 10,000-line bounded scrollback.
pub struct Terminal {
    pub columns: usize,
    pub rows: usize,
    lines: Vec<ScreenRow>,
    alt_saved: Option<SavedScreen>,
    pub cursor: (usize, usize),
    pub cursor_visible: bool,
    /// DECCKM (`?1h`/`?1l`): application cursor keys send SS3 (`\x1bOA`) instead of CSI (`\x1b[A`).
    pub application_cursor_keys: bool,
    /// X10/normal/button/any-event mouse reporting (`?1000h`, `?1002h`, `?1003h`).
    pub mouse_reporting: bool,
    /// SGR extended mouse coordinates (`?1006h`).
    pub mouse_sgr: bool,
    /// Button-drag or any-motion tracking (`?1002h`, `?1003h`).
    pub mouse_motion: bool,
    /// Bracketed paste (`?2004h`).
    pub bracketed_paste: bool,
    /// Focus in/out reports (`?1004h`).
    pub focus_events: bool,
    /// Synchronized output (`?2026h`): the frame is mid-update.
    pub synchronized: bool,
    pub cursor_shape: CursorShape,
    /// Text an application set with OSC 52, for the clipboard.
    pub clipboard_request: Option<String>,
    /// IRM (`CSI 4 h`).
    insert_mode: bool,
    tab_stops: Vec<bool>,
    responses: Vec<u8>,
    style: Cell,
    /// DECSTBM scrolling region, inclusive row bounds.
    scroll_top: usize,
    scroll_bottom: usize,
    /// DECAWM (`?7h`/`?7l`).
    autowrap: bool,
    /// G0 holds DEC special graphics (`ESC ( 0`).
    line_drawing: bool,
    saved_cursor: Option<SavedCursor>,
    /// Last printed character, repeated by REP (`CSI b`).
    last_char: char,
    state: ParseState,
    scrollback: VecDeque<ScrollEntry>,
    scroll_from_bottom: usize,
    pub title: Option<String>,
    pub title_changed: bool,
    /// Current working directory reported via OSC 7.
    pub cwd: Option<PathBuf>,
    /// Interned OSC 8 hyperlink URIs (1-based IDs in `Cell::hyperlink`).
    hyperlinks: Vec<Arc<str>>,
    hyperlink_index: HashMap<Arc<str>, u16>,
    utf8: Vec<u8>,
    next_version: u64,
    total_scrolled: u64,
    /// Bumped whenever scrollback lines change or are renumbered (erase,
    /// reflow, alternate screen), so a [`SearchIndex`] rescans them.
    scrollback_epoch: u64,
}

impl Terminal {
    pub fn new(columns: usize, rows: usize) -> Self {
        let columns = columns.max(1);
        let rows = rows.max(1);
        let mut next_version = 1u64;
        let lines = (0..rows)
            .map(|_| {
                let v = next_version;
                next_version += 1;
                ScreenRow::blank(columns, v)
            })
            .collect();
        Self {
            columns,
            rows,
            lines,
            alt_saved: None,
            cursor: (0, 0),
            cursor_visible: true,
            application_cursor_keys: false,
            mouse_reporting: false,
            mouse_sgr: false,
            mouse_motion: false,
            bracketed_paste: false,
            focus_events: false,
            synchronized: false,
            cursor_shape: CursorShape::Block,
            clipboard_request: None,
            insert_mode: false,
            tab_stops: default_tab_stops(columns),
            responses: Vec::new(),
            style: Cell::default(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            autowrap: true,
            line_drawing: false,
            saved_cursor: None,
            last_char: ' ',
            state: ParseState::Ground,
            scrollback: VecDeque::new(),
            scroll_from_bottom: 0,
            title: None,
            title_changed: false,
            cwd: None,
            hyperlinks: Vec::new(),
            hyperlink_index: HashMap::new(),
            utf8: Vec::with_capacity(4),
            next_version,
            total_scrolled: 0,
            scrollback_epoch: 0,
        }
    }

    /// Returns the OSC 8 hyperlink URI at `(abs_line, col)`, if any.
    pub fn hyperlink_at_abs(&self, abs_line: u64, col: usize) -> Option<&str> {
        let id = self.cell_at_abs(abs_line, col)?.hyperlink;
        if id == 0 {
            return None;
        }
        self.hyperlinks.get((id - 1) as usize).map(Arc::as_ref)
    }

    /// The visible text of the OSC 8 link under `(abs_line, col)`: the run
    /// of cells on that line carrying the same link.
    pub fn hyperlink_text_at_abs(&self, abs_line: u64, col: usize) -> Option<String> {
        let id = self.cell_at_abs(abs_line, col)?.hyperlink;
        if id == 0 {
            return None;
        }
        let same = |c: usize| {
            self.cell_at_abs(abs_line, c)
                .filter(|cell| cell.hyperlink == id)
        };
        let mut start = col;
        while start > 0 && same(start - 1).is_some() {
            start -= 1;
        }
        let text: String = (start..self.columns)
            .map_while(same)
            .map(|cell| cell.character)
            .filter(|&c| c != WIDE_SPACER)
            .collect();
        Some(text.trim().to_owned())
    }

    fn cell_at_abs(&self, abs_line: u64, col: usize) -> Option<Cell> {
        if col >= self.columns {
            return None;
        }
        let oldest = self.oldest_abs_line();
        if abs_line < self.total_scrolled {
            if abs_line < oldest || self.alt_saved.is_some() {
                return None;
            }
            let idx = (abs_line - oldest) as usize;
            Some(self.scrollback.get(idx)?.line.cell_at(col))
        } else {
            let screen_idx = (abs_line - self.total_scrolled) as usize;
            self.lines.get(screen_idx)?.cells.get(col).copied()
        }
    }

    fn intern_hyperlink(&mut self, uri: &str) -> u16 {
        if uri.is_empty() || uri.len() > MAX_HYPERLINK_LEN || uri.chars().any(char::is_control) {
            return 0;
        }
        if let Some(&id) = self.hyperlink_index.get(uri) {
            return id;
        }
        if self.hyperlinks.len() >= MAX_HYPERLINKS {
            return 0;
        }
        let arc: Arc<str> = Arc::from(uri);
        let id = (self.hyperlinks.len() + 1) as u16;
        self.hyperlinks.push(Arc::clone(&arc));
        self.hyperlink_index.insert(arc, id);
        id
    }

    /// Replies (device attributes, cursor reports) owed to the application.
    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.responses)
    }

    fn respond(&mut self, bytes: &[u8]) {
        if self.responses.len() + bytes.len() <= RESPONSE_LIMIT {
            self.responses.extend_from_slice(bytes);
        }
    }

    pub fn on_alt_screen(&self) -> bool {
        self.alt_saved.is_some()
    }

    /// Encodes a mouse press/release/wheel event at 0-based `(col, row)` when
    /// mouse reporting is enabled. `button` uses xterm codes (`0` left,
    /// `64` wheel up, `65` wheel down).
    pub fn encode_mouse(
        &self,
        button: u8,
        col: usize,
        row: usize,
        pressed: bool,
    ) -> Option<Vec<u8>> {
        if !self.mouse_reporting {
            return None;
        }
        let x = col.saturating_add(1);
        let y = row.saturating_add(1);
        if self.mouse_sgr {
            let suffix = if pressed { 'M' } else { 'm' };
            Some(format!("\x1b[<{button};{x};{y}{suffix}").into_bytes())
        } else {
            let cb = if pressed { button } else { 3 }.saturating_add(32);
            let cx = (x.min(223) as u8).saturating_add(32);
            let cy = (y.min(223) as u8).saturating_add(32);
            Some(vec![0x1b, b'[', b'M', cb, cx, cy])
        }
    }

    fn alloc_version(&mut self) -> u64 {
        let v = self.next_version;
        self.next_version = self.next_version.wrapping_add(1).max(1);
        v
    }

    fn touch_row(&mut self, row: usize) -> &mut Vec<Cell> {
        let v = self.alloc_version();
        let entry = &mut self.lines[row];
        entry.version = v;
        Arc::make_mut(&mut entry.cells)
    }

    fn clear_row(&mut self, row: usize) {
        let v = self.alloc_version();
        let cols = self.columns;
        let blank = self.blank_cell();
        let cells = Arc::make_mut(&mut self.lines[row].cells);
        cells.resize(cols, blank);
        cells.fill(blank);
        self.lines[row].version = v;
        self.lines[row].wrapped = false;
    }

    /// Erased cells take the current background (xterm `bce`).
    fn blank_cell(&self) -> Cell {
        Cell {
            bg: self.style.bg,
            ..Cell::default()
        }
    }

    fn blank_row(&mut self) -> ScreenRow {
        let v = self.alloc_version();
        ScreenRow::filled(self.columns, v, self.blank_cell())
    }

    fn full_region(&self) -> bool {
        self.scroll_top == 0 && self.scroll_bottom + 1 == self.rows
    }

    fn reset_region(&mut self) {
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
    }

    pub fn scrollback_len(&self) -> usize {
        if self.alt_saved.is_some() {
            0
        } else {
            self.scrollback.len()
        }
    }

    pub fn scroll_from_bottom(&self) -> usize {
        if self.alt_saved.is_some() {
            0
        } else {
            self.scroll_from_bottom.min(self.scrollback.len())
        }
    }

    /// The screen's characters, row after row.
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        self.lines
            .iter()
            .flat_map(|row| row.cells.iter().map(|cell| cell.character))
            .collect()
    }

    pub fn total_lines(&self) -> usize {
        self.scrollback_len() + self.rows
    }

    pub fn oldest_abs_line(&self) -> u64 {
        self.total_scrolled
            .saturating_sub(self.scrollback_len() as u64)
    }

    pub fn scroll_offset_from_top(&self) -> usize {
        self.scrollback_len()
            .saturating_sub(self.scroll_from_bottom())
    }

    pub fn top_abs_line(&self) -> u64 {
        self.oldest_abs_line() + self.scroll_offset_from_top() as u64
    }

    pub fn scroll_up(&mut self, lines: usize) -> bool {
        if self.alt_saved.is_some() {
            return false;
        }
        let next = (self.scroll_from_bottom + lines).min(self.scrollback.len());
        let changed = next != self.scroll_from_bottom;
        self.scroll_from_bottom = next;
        changed
    }

    pub fn scroll_down(&mut self, lines: usize) -> bool {
        if self.alt_saved.is_some() {
            return false;
        }
        let next = self.scroll_from_bottom.saturating_sub(lines);
        let changed = next != self.scroll_from_bottom;
        self.scroll_from_bottom = next;
        changed
    }

    pub fn scroll_to_top(&mut self) -> bool {
        if self.alt_saved.is_some() {
            return false;
        }
        let next = self.scrollback.len();
        let changed = next != self.scroll_from_bottom;
        self.scroll_from_bottom = next;
        changed
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        let changed = self.scroll_from_bottom != 0;
        self.scroll_from_bottom = 0;
        changed
    }

    pub fn scroll_to_fraction(&mut self, fraction: f32) -> bool {
        if self.alt_saved.is_some() || self.scrollback.is_empty() {
            return false;
        }
        let max_scroll = self.scrollback.len();
        let from_top = ((fraction.clamp(0.0, 1.0)) * max_scroll as f32).round() as usize;
        let next = max_scroll.saturating_sub(from_top.min(max_scroll));
        let changed = next != self.scroll_from_bottom;
        self.scroll_from_bottom = next;
        changed
    }

    pub fn scroll_to_abs_line(&mut self, abs_line: u64) -> bool {
        if self.alt_saved.is_some() {
            return false;
        }
        let oldest = self.oldest_abs_line();
        let newest_top = self.total_scrolled;
        let target_top = abs_line
            .saturating_sub((self.rows / 2) as u64)
            .clamp(oldest, newest_top);
        let next = (newest_top - target_top) as usize;
        let changed = next.min(self.scrollback.len()) != self.scroll_from_bottom;
        self.scroll_from_bottom = next.min(self.scrollback.len());
        changed
    }

    pub fn visible_cursor(&self) -> Option<(usize, usize)> {
        if !self.cursor_visible || self.scroll_from_bottom() > 0 {
            return None;
        }
        Some((
            self.cursor.0.min(self.columns.saturating_sub(1)),
            self.cursor.1.min(self.rows.saturating_sub(1)),
        ))
    }

    pub fn visible_rows(&self) -> (u64, Vec<VisibleRow>) {
        let oldest = self.oldest_abs_line();
        let sb_len = self.scrollback_len();
        let top_abs = self.top_abs_line();
        let mut out = Vec::with_capacity(self.rows);
        for r in 0..self.rows {
            let abs = top_abs + r as u64;
            if abs < self.total_scrolled && sb_len > 0 {
                let sb_idx = (abs - oldest) as usize;
                if let Some(entry) = self.scrollback.get(sb_idx) {
                    out.push(VisibleRow {
                        abs_line: entry.id,
                        version: 0,
                        cells: RowCells::Scroll(Arc::clone(&entry.line)),
                    });
                }
            } else {
                let screen_idx = (abs - self.total_scrolled) as usize;
                if let Some(row) = self.lines.get(screen_idx) {
                    out.push(VisibleRow {
                        abs_line: abs,
                        version: row.version,
                        cells: RowCells::Screen(Arc::clone(&row.cells)),
                    });
                }
            }
        }
        (top_abs, out)
    }

    #[cfg(test)]
    pub fn screen_cell(&self, col: usize, row: usize) -> Cell {
        self.lines[row].cells[col]
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if matches!(self.state, ParseState::Ground)
                && !self.utf8.is_empty()
                && byte & 0xc0 != 0x80
            {
                self.utf8.clear();
                self.put('\u{fffd}');
            }
            match &mut self.state {
                ParseState::Ground => match byte {
                    0x1b => self.state = ParseState::Escape,
                    b'\r' => self.cursor.0 = 0,
                    b'\n' | 0x0b | 0x0c => self.newline(),
                    8 => self.cursor.0 = self.cursor.0.min(self.columns - 1).saturating_sub(1),
                    b'\t' => self.tab_forward(1),
                    0x20..=0x7e => self.put(byte as char),
                    0x80..=0xff => {
                        self.utf8.push(byte);
                        let expected = match self.utf8[0] {
                            0xc2..=0xdf => 2,
                            0xe0..=0xef => 3,
                            0xf0..=0xf4 => 4,
                            _ => 1,
                        };
                        if self.utf8.len() == expected {
                            let character = std::str::from_utf8(&self.utf8)
                                .ok()
                                .and_then(|value| value.chars().next())
                                .unwrap_or('\u{fffd}');
                            self.utf8.clear();
                            self.put(character);
                        }
                    }
                    _ => {}
                },
                ParseState::Escape => {
                    self.state = match byte {
                        b'[' => ParseState::Csi {
                            buf: [0; 64],
                            len: 0,
                        },
                        b']' => ParseState::Osc(Vec::new()),
                        b'(' => ParseState::Charset(true),
                        b')' | b'*' | b'+' => ParseState::Charset(false),
                        b'M' => {
                            self.reverse_index();
                            ParseState::Ground
                        }
                        b'D' => {
                            self.index();
                            ParseState::Ground
                        }
                        b'E' => {
                            self.cursor.0 = 0;
                            self.index();
                            ParseState::Ground
                        }
                        b'7' => {
                            self.save_cursor();
                            ParseState::Ground
                        }
                        b'8' => {
                            self.restore_cursor();
                            ParseState::Ground
                        }
                        b'c' => {
                            self.reset();
                            ParseState::Ground
                        }
                        b'H' => {
                            if let Some(stop) = self.tab_stops.get_mut(self.cursor.0) {
                                *stop = true;
                            }
                            ParseState::Ground
                        }
                        b'P' | b'X' | b'^' | b'_' => ParseState::Ignore { escape: false },
                        // Other intermediates (`ESC % G`, `ESC # 8`) take one more byte.
                        0x20..=0x2f => ParseState::Charset(false),
                        // A second ESC cancels the first and starts afresh.
                        0x1b => ParseState::Escape,
                        _ => ParseState::Ground,
                    };
                }
                ParseState::Charset(g0) => {
                    if *g0 {
                        self.line_drawing = byte == b'0';
                    }
                    self.state = ParseState::Ground;
                }
                ParseState::Csi { buf, len } if (0x40..=0x7e).contains(&byte) => {
                    let parameters = *buf;
                    let param_len = usize::from(*len);
                    self.state = ParseState::Ground;
                    self.csi(&parameters[..param_len], byte);
                }
                ParseState::Csi { .. } if byte == 0x1b => self.state = ParseState::Escape,
                ParseState::Csi { .. } if byte == 0x18 || byte == 0x1a => {
                    self.state = ParseState::Ground;
                }
                ParseState::Csi { buf, len } if usize::from(*len) < buf.len() => {
                    buf[usize::from(*len)] = byte;
                    *len += 1;
                }
                ParseState::Csi { .. } => self.state = ParseState::Ground,
                ParseState::Ignore { escape } => {
                    if byte == 0x07 || (*escape && byte == b'\\') {
                        self.state = ParseState::Ground;
                    } else if *escape {
                        // The ESC cancelled the string and starts a
                        // sequence of its own, as in `OscEsc`.
                        self.state = ParseState::Escape;
                        self.feed(&[byte]);
                    } else {
                        *escape = byte == 0x1b;
                    }
                }
                ParseState::Osc(buf) => {
                    if byte == 0x07 {
                        let payload = std::mem::take(buf);
                        self.state = ParseState::Ground;
                        self.osc(&payload);
                    } else if byte == 0x1b {
                        let payload = std::mem::take(buf);
                        self.state = ParseState::OscEsc(payload);
                    } else if buf.len() < OSC_LIMIT {
                        buf.push(byte);
                    } else {
                        self.state = ParseState::Ignore { escape: false };
                    }
                }
                ParseState::OscEsc(buf) => {
                    let payload = std::mem::take(buf);
                    self.state = ParseState::Ground;
                    if byte == b'\\' {
                        self.osc(&payload);
                    } else {
                        // The ESC cancelled the OSC and starts a sequence
                        // of its own (`ESC [ … m`), not literal text.
                        self.state = ParseState::Escape;
                        self.feed(&[byte]);
                    }
                }
            }
        }
    }

    fn osc(&mut self, bytes: &[u8]) {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return;
        };
        if let Some(rest) = text.strip_prefix("7;") {
            if let Some(path) = parse_osc7_cwd(rest) {
                self.cwd = Some(path);
            }
            return;
        }
        if let Some(rest) = text.strip_prefix("8;") {
            // OSC 8 ; params ; uri
            if let Some((_params, uri)) = rest.split_once(';') {
                let uri = uri.trim();
                self.style.hyperlink = if uri.is_empty() {
                    0
                } else {
                    self.intern_hyperlink(uri)
                };
            }
            return;
        }
        let title_raw = text
            .strip_prefix("0;")
            .or_else(|| text.strip_prefix("2;"))
            .map(str::trim);
        if let Some(rest) = text.strip_prefix("52;") {
            // Write-only: clipboard queries (`?`) are never answered.
            if let Some((_, data)) = rest.split_once(';')
                && data != "?"
                && let Some(decoded) = base64_decode(data.as_bytes())
                && let Ok(clip) = String::from_utf8(decoded)
            {
                self.clipboard_request = Some(clip);
            }
            return;
        }
        if let Some(raw) = title_raw {
            let clean: String = raw.chars().filter(|c| !c.is_control()).take(64).collect();
            let next = (!clean.is_empty()).then_some(clean);
            if self.title != next {
                self.title = next;
                self.title_changed = true;
            }
        }
    }

    fn put(&mut self, character: char) {
        let character = if self.line_drawing {
            dec_line_drawing(character)
        } else {
            character
        };
        // Combining marks have no cell of their own to live in.
        let width = char_width(character).min(self.columns);
        if width == 0 {
            return;
        }
        self.last_char = character;
        if self.cursor.0 + width > self.columns {
            if self.autowrap {
                let row = self.cursor.1;
                if self.cursor.0 < self.columns {
                    // A wide character did not fit in the last column. The
                    // cell it leaves is not text: reflow and copy skip it.
                    let last = self.columns - 1;
                    self.touch_row(row)[last] = Cell {
                        character: WIDE_SPACER,
                        ..Cell::default()
                    };
                }
                self.lines[row].wrapped = true;
                self.cursor.0 = 0;
                self.newline();
            } else {
                self.cursor.0 = self.columns - width;
            }
        }
        let (col, row) = self.cursor;
        let cols = self.columns;
        let style = self.style;
        let insert = self.insert_mode;
        let cells = self.touch_row(row);
        if insert {
            cells.copy_within(col..cols - width, col + width);
        }
        // Never leave half of a double-width character behind.
        if col > 0
            && cells[col].character == WIDE_SPACER
            && char_width(cells[col - 1].character) == 2
        {
            cells[col - 1].character = ' ';
        }
        let end = col + width;
        if end < cols && cells[end].character == WIDE_SPACER {
            cells[end].character = ' ';
        }
        cells[col] = Cell { character, ..style };
        if width == 2 {
            cells[col + 1] = Cell {
                character: WIDE_SPACER,
                ..style
            };
        }
        self.cursor.0 += width;
    }

    fn tab_forward(&mut self, count: usize) {
        for _ in 0..count {
            let start = (self.cursor.0 + 1).min(self.columns);
            self.cursor.0 = (start..self.columns)
                .find(|&c| self.tab_stops[c])
                .unwrap_or(self.columns - 1);
        }
    }

    fn tab_backward(&mut self, count: usize) {
        for _ in 0..count {
            let end = self.cursor.0.min(self.columns);
            self.cursor.0 = (0..end).rev().find(|&c| self.tab_stops[c]).unwrap_or(0);
        }
    }

    /// DECSTR (`CSI ! p`): modes back to default, screen untouched.
    fn soft_reset(&mut self) {
        self.style = Cell::default();
        self.reset_region();
        self.autowrap = true;
        self.insert_mode = false;
        self.line_drawing = false;
        self.saved_cursor = None;
        self.cursor_visible = true;
        self.application_cursor_keys = false;
        self.cursor_shape = CursorShape::Block;
    }

    /// Mode state for DECRQM: 1 set, 2 reset, 0 unrecognised.
    fn private_mode_state(&self, mode: usize) -> u8 {
        let state = match mode {
            1 => self.application_cursor_keys,
            7 => self.autowrap,
            25 => self.cursor_visible,
            1000 => self.mouse_reporting && !self.mouse_motion,
            1002 | 1003 => self.mouse_motion,
            1004 => self.focus_events,
            1006 => self.mouse_sgr,
            47 | 1047 | 1049 => self.alt_saved.is_some(),
            2004 => self.bracketed_paste,
            2026 => self.synchronized,
            _ => return 0,
        };
        if state { 1 } else { 2 }
    }

    /// CSI sequences with a `<`, `=`, `>` prefix or intermediate bytes.
    fn csi_extended(
        &mut self,
        prefix: Option<u8>,
        intermediates: &[u8],
        parameters: &[usize],
        final_byte: u8,
    ) {
        let first = parameters.first().copied().unwrap_or(0);
        match (prefix, intermediates, final_byte) {
            // Secondary device attributes: VT220-class, firmware 10.
            (Some(b'>'), [], b'c') => self.respond(b"\x1b[>1;10;0c"),
            (Some(b'>'), [], b'q') => self.respond(b"\x1bP>|Onyx\x1b\\"),
            (None, b" ", b'q') => {
                self.cursor_shape = match first {
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => CursorShape::Block,
                };
            }
            (None, b"!", b'p') => self.soft_reset(),
            (Some(b'?'), b"$", b'p') => {
                let state = self.private_mode_state(first);
                self.respond(format!("\x1b[?{first};{state}$y").as_bytes());
            }
            _ => {}
        }
    }

    fn newline(&mut self) {
        self.index();
    }

    /// IND: move down one row, scrolling the region at its bottom margin.
    fn index(&mut self) {
        if self.cursor.1 == self.scroll_bottom {
            self.scroll_region_up(1);
        } else if self.cursor.1 + 1 < self.rows {
            self.cursor.1 += 1;
        }
    }

    /// RI: move up one row, scrolling the region down at its top margin.
    fn reverse_index(&mut self) {
        if self.cursor.1 == self.scroll_top {
            self.scroll_region_down(1);
        } else if self.cursor.1 > 0 {
            self.cursor.1 -= 1;
        }
    }

    /// Scrolls the region up `count` rows. A full-screen scroll on the
    /// primary screen keeps the departing rows in scrollback.
    fn scroll_region_up(&mut self, count: usize) {
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        let count = count.min(bottom + 1 - top);
        let keep = self.alt_saved.is_none() && self.full_region();
        for _ in 0..count {
            let removed = self.lines.remove(top);
            if keep {
                self.push_scrollback(&removed.cells, removed.wrapped);
            }
            let blank = self.blank_row();
            self.lines.insert(bottom, blank);
        }
    }

    fn scroll_region_down(&mut self, count: usize) {
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        let count = count.min(bottom + 1 - top);
        for _ in 0..count {
            self.lines.remove(bottom);
            let blank = self.blank_row();
            self.lines.insert(top, blank);
        }
    }

    fn push_scrollback(&mut self, cells: &[Cell], wrapped: bool) {
        let id = self.total_scrolled;
        let line = Arc::new(ScrollLine::from_cells(cells));
        self.scrollback.push_back(ScrollEntry { id, line, wrapped });
        if self.scrollback.len() > MAX_SCROLLBACK {
            self.scrollback.pop_front();
        }
        self.total_scrolled += 1;
        if self.scroll_from_bottom > 0 {
            self.scroll_from_bottom = (self.scroll_from_bottom + 1).min(self.scrollback.len());
        }
    }

    /// IL/DL act only inside the scrolling region and home the column.
    fn insert_lines(&mut self, count: usize) {
        let row = self.cursor.1;
        if row < self.scroll_top || row > self.scroll_bottom {
            return;
        }
        let top = std::mem::replace(&mut self.scroll_top, row);
        self.scroll_region_down(count);
        self.scroll_top = top;
        self.cursor.0 = 0;
    }

    fn delete_lines(&mut self, count: usize) {
        let row = self.cursor.1;
        if row < self.scroll_top || row > self.scroll_bottom {
            return;
        }
        let top = std::mem::replace(&mut self.scroll_top, row);
        self.scroll_region_up_in_place(count);
        self.scroll_top = top;
        self.cursor.0 = 0;
    }

    /// Like [`Self::scroll_region_up`] but never feeds scrollback.
    fn scroll_region_up_in_place(&mut self, count: usize) {
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        let count = count.min(bottom + 1 - top);
        for _ in 0..count {
            self.lines.remove(top);
            let blank = self.blank_row();
            self.lines.insert(bottom, blank);
        }
    }

    fn save_cursor(&mut self) {
        self.saved_cursor = Some(SavedCursor {
            cursor: self.cursor,
            style: self.style,
            line_drawing: self.line_drawing,
        });
    }

    fn restore_cursor(&mut self) {
        let saved = self.saved_cursor.unwrap_or(SavedCursor {
            cursor: (0, 0),
            style: Cell::default(),
            line_drawing: false,
        });
        self.cursor = (
            saved.cursor.0.min(self.columns - 1),
            saved.cursor.1.min(self.rows - 1),
        );
        self.style = saved.style;
        self.line_drawing = saved.line_drawing;
    }

    /// RIS (`ESC c`): back to power-on state; scrollback is kept.
    fn reset(&mut self) {
        self.alt_saved = None;
        self.scrollback_epoch += 1;
        self.style = Cell::default();
        self.reset_region();
        self.autowrap = true;
        self.line_drawing = false;
        self.saved_cursor = None;
        self.cursor_visible = true;
        self.application_cursor_keys = false;
        self.mouse_reporting = false;
        self.mouse_motion = false;
        self.mouse_sgr = false;
        self.bracketed_paste = false;
        self.focus_events = false;
        self.synchronized = false;
        self.insert_mode = false;
        self.cursor_shape = CursorShape::Block;
        self.tab_stops = default_tab_stops(self.columns);
        for r in 0..self.rows {
            self.clear_row(r);
        }
        self.cursor = (0, 0);
    }

    fn csi(&mut self, bytes: &[u8], final_byte: u8) {
        let prefix = match bytes.first() {
            Some(&byte @ (b'<' | b'=' | b'>' | b'?')) => Some(byte),
            _ => None,
        };
        let body = &bytes[usize::from(prefix.is_some())..];
        let split = body
            .iter()
            .position(|byte| (0x20..=0x2f).contains(byte))
            .unwrap_or(body.len());
        let (body, intermediates) = body.split_at(split);
        let text = std::str::from_utf8(body).unwrap_or("");
        let private = prefix == Some(b'?');
        // Sub-parameters (`4:3`) count as their leading value outside SGR.
        // Values saturate at 65535 (as in xterm), so cursor arithmetic on
        // them cannot overflow.
        let mut param_buf = [0usize; 64];
        let mut param_len = 0usize;
        if !text.is_empty() {
            for value in text.split(';') {
                if param_len == param_buf.len() {
                    break;
                }
                let lead = value.split(':').next().unwrap_or("");
                param_buf[param_len] = parse_parameter(lead);
                param_len += 1;
            }
        }
        let parameters = &param_buf[..param_len];
        if !intermediates.is_empty() || matches!(prefix, Some(b'<' | b'=' | b'>')) {
            self.csi_extended(prefix, intermediates, parameters, final_byte);
            return;
        }
        let parameter = |index: usize, default: usize| {
            parameters
                .get(index)
                .copied()
                .filter(|value| *value != 0)
                .unwrap_or(default)
        };
        match final_byte {
            b'A' => {
                let floor = if self.cursor.1 >= self.scroll_top {
                    self.scroll_top
                } else {
                    0
                };
                self.cursor.1 = self.cursor.1.saturating_sub(parameter(0, 1)).max(floor);
            }
            b'B' => {
                let ceiling = if self.cursor.1 <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows - 1
                };
                self.cursor.1 = (self.cursor.1 + parameter(0, 1)).min(ceiling);
            }
            b'C' => self.cursor.0 = (self.cursor.0 + parameter(0, 1)).min(self.columns - 1),
            b'D' => self.cursor.0 = self.cursor.0.saturating_sub(parameter(0, 1)),
            b'E' => {
                self.cursor.1 = (self.cursor.1 + parameter(0, 1)).min(self.rows - 1);
                self.cursor.0 = 0;
            }
            b'F' => {
                self.cursor.1 = self.cursor.1.saturating_sub(parameter(0, 1));
                self.cursor.0 = 0;
            }
            b'G' => {
                self.cursor.0 = parameter(0, 1).saturating_sub(1).min(self.columns - 1);
            }
            b'd' => {
                self.cursor.1 = parameter(0, 1).saturating_sub(1).min(self.rows - 1);
            }
            b'H' | b'f' => {
                self.cursor.1 = parameter(0, 1).saturating_sub(1).min(self.rows - 1);
                self.cursor.0 = parameter(1, 1).saturating_sub(1).min(self.columns - 1);
            }
            b'J' => {
                let mode = parameters.first().copied().unwrap_or(0);
                let col = self.cursor.0.min(self.columns - 1);
                let row = self.cursor.1;
                let blank = self.blank_cell();
                match mode {
                    0 => {
                        self.touch_row(row)[col..].fill(blank);
                        self.lines[row].wrapped = false;
                        for r in (row + 1)..self.rows {
                            self.clear_row(r);
                        }
                    }
                    1 => {
                        for r in 0..row {
                            self.clear_row(r);
                        }
                        let end = (col + 1).min(self.columns);
                        self.touch_row(row)[..end].fill(blank);
                    }
                    2 => {
                        for r in 0..self.rows {
                            self.clear_row(r);
                        }
                    }
                    // xterm's "erase saved lines": the screen stays.
                    3 => {
                        self.scrollback_epoch += 1;
                        self.scrollback.clear();
                        self.scroll_from_bottom = 0;
                    }
                    _ => {}
                }
            }
            b'K' => {
                let mode = parameters.first().copied().unwrap_or(0);
                let col = self.cursor.0.min(self.columns - 1);
                let row = self.cursor.1;
                let blank = self.blank_cell();
                match mode {
                    0 => {
                        self.touch_row(row)[col..].fill(blank);
                        self.lines[row].wrapped = false;
                    }
                    1 => {
                        let end = (col + 1).min(self.columns);
                        self.touch_row(row)[..end].fill(blank);
                    }
                    2 => self.clear_row(row),
                    _ => {}
                }
            }
            b'P' => {
                let n = parameter(0, 1);
                let col = self.cursor.0.min(self.columns - 1);
                let cols = self.columns;
                let blank = self.blank_cell();
                let row = self.touch_row(self.cursor.1);
                let count = n.min(cols - col);
                row.copy_within(col + count..cols, col);
                row[cols - count..cols].fill(blank);
            }
            b'@' => {
                let n = parameter(0, 1);
                let col = self.cursor.0.min(self.columns - 1);
                let cols = self.columns;
                let blank = self.blank_cell();
                let row = self.touch_row(self.cursor.1);
                let count = n.min(cols - col);
                row.copy_within(col..cols - count, col + count);
                row[col..col + count].fill(blank);
            }
            b'X' => {
                let n = parameter(0, 1);
                let col = self.cursor.0.min(self.columns - 1);
                let end = (col + n).min(self.columns);
                let blank = self.blank_cell();
                self.touch_row(self.cursor.1)[col..end].fill(blank);
            }
            b'L' => self.insert_lines(parameter(0, 1)),
            b'M' => self.delete_lines(parameter(0, 1)),
            b'S' if !private => self.scroll_region_up(parameter(0, 1)),
            // `CSI T` with five parameters is mouse highlight tracking.
            b'T' if !private && parameters.len() <= 1 => {
                self.scroll_region_down(parameter(0, 1));
            }
            b'b' if !private => {
                let n = parameter(0, 1).min(self.columns * self.rows);
                let character = self.last_char;
                let drawing = std::mem::replace(&mut self.line_drawing, false);
                for _ in 0..n {
                    self.put(character);
                }
                self.line_drawing = drawing;
            }
            b'r' if !private => {
                let top = parameter(0, 1) - 1;
                let bottom = parameter(1, self.rows).min(self.rows) - 1;
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                    self.cursor = (0, 0);
                }
            }
            b's' if !private && parameters.is_empty() => self.save_cursor(),
            b'u' if !private && parameters.is_empty() => self.restore_cursor(),
            b'm' if !private => self.sgr(text),
            b'c' if !private && parameters.iter().all(|&p| p == 0) => {
                // Primary device attributes: VT220 with ANSI colour.
                self.respond(b"\x1b[?62;22c");
            }
            b'n' => {
                let row = self.cursor.1 + 1;
                let col = self.cursor.0.min(self.columns - 1) + 1;
                match (private, parameters.first().copied().unwrap_or(0)) {
                    (false, 5) => self.respond(b"\x1b[0n"),
                    (false, 6) => self.respond(format!("\x1b[{row};{col}R").as_bytes()),
                    (true, 6) => self.respond(format!("\x1b[?{row};{col}R").as_bytes()),
                    _ => {}
                }
            }
            b'I' if !private => self.tab_forward(parameter(0, 1)),
            b'Z' if !private => self.tab_backward(parameter(0, 1)),
            b'g' if !private => match parameters.first().copied().unwrap_or(0) {
                0 => {
                    if let Some(stop) = self.tab_stops.get_mut(self.cursor.0) {
                        *stop = false;
                    }
                }
                3 => self.tab_stops.fill(false),
                _ => {}
            },
            b'h' | b'l' if !private => {
                if parameters.contains(&4) {
                    self.insert_mode = final_byte == b'h';
                }
            }
            b'h' if private => {
                for &p in parameters {
                    match p {
                        1 => self.application_cursor_keys = true,
                        7 => self.autowrap = true,
                        25 => self.cursor_visible = true,
                        1000 => self.mouse_reporting = true,
                        1002 | 1003 => {
                            self.mouse_reporting = true;
                            self.mouse_motion = true;
                        }
                        1004 => self.focus_events = true,
                        1006 => self.mouse_sgr = true,
                        2004 => self.bracketed_paste = true,
                        2026 => self.synchronized = true,
                        1049 | 1047 | 47 if self.alt_saved.is_none() => {
                            let saved_lines = std::mem::replace(
                                &mut self.lines,
                                (0..self.rows)
                                    .map(|_| {
                                        let v = self.next_version;
                                        self.next_version =
                                            self.next_version.wrapping_add(1).max(1);
                                        ScreenRow::blank(self.columns, v)
                                    })
                                    .collect(),
                            );
                            self.scrollback_epoch += 1;
                            self.alt_saved = Some(SavedScreen {
                                lines: saved_lines,
                                size: (self.columns, self.rows),
                                cursor: self.cursor,
                                style: self.style,
                            });
                            self.cursor = (0, 0);
                            self.scroll_from_bottom = 0;
                        }
                        _ => {}
                    }
                }
            }
            b'l' if private => {
                for &p in parameters {
                    match p {
                        1 => self.application_cursor_keys = false,
                        7 => self.autowrap = false,
                        25 => self.cursor_visible = false,
                        1000 | 1002 | 1003 => {
                            self.mouse_reporting = false;
                            self.mouse_motion = false;
                        }
                        1004 => self.focus_events = false,
                        1006 => self.mouse_sgr = false,
                        2004 => self.bracketed_paste = false,
                        2026 => self.synchronized = false,
                        1049 | 1047 | 47 => {
                            if let Some(saved) = self.alt_saved.take() {
                                self.scrollback_epoch += 1;
                                // A resize meanwhile applies to the saved
                                // screen now, as if it had been visible.
                                let (columns, rows) = (self.columns, self.rows);
                                (self.columns, self.rows) = saved.size;
                                self.lines = saved.lines;
                                self.cursor = saved.cursor;
                                self.style = saved.style;
                                self.resize(columns, rows);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// SGR, accepting both `38;5;n` and colon sub-parameter (`38:2::r:g:b`,
    /// `4:3`) forms, parsed entirely on the stack.
    fn sgr(&mut self, text: &str) {
        #[derive(Clone, Copy)]
        struct SgrGroup {
            values: [u16; 6],
            len: u8,
        }
        impl SgrGroup {
            const EMPTY: Self = Self {
                values: [0; 6],
                len: 0,
            };
            fn get(&self, index: usize) -> Option<usize> {
                (index < usize::from(self.len)).then(|| usize::from(self.values[index]))
            }
            fn len(&self) -> usize {
                usize::from(self.len)
            }
        }

        let mut group_buf = [SgrGroup::EMPTY; 32];
        let mut group_len = 0usize;
        if text.is_empty() {
            group_buf[0] = SgrGroup {
                values: [0; 6],
                len: 1,
            };
            group_len = 1;
        } else {
            for part in text.split(';') {
                if group_len == group_buf.len() {
                    break;
                }
                let mut g = SgrGroup::EMPTY;
                for sub in part.split(':') {
                    if usize::from(g.len) == g.values.len() {
                        break;
                    }
                    g.values[usize::from(g.len)] = parse_parameter(sub) as u16;
                    g.len += 1;
                }
                group_buf[group_len] = g;
                group_len += 1;
            }
        }
        let groups = &group_buf[..group_len];
        let lead = |index: usize| groups.get(index).map(|group| usize::from(group.values[0]));
        let channel = |value: usize| value.min(255) as u8;
        let mut i = 0usize;
        while i < groups.len() {
            let group = &groups[i];
            let value = usize::from(group.values[0]);
            match value {
                0 => {
                    // Per OSC 8, SGR reset clears text attributes/colors without closing an active hyperlink.
                    let hyperlink = self.style.hyperlink;
                    self.style = Cell {
                        hyperlink,
                        ..Cell::default()
                    };
                }
                1 => self.style.attrs |= ATTR_BOLD,
                2 => self.style.attrs |= ATTR_DIM,
                3 => self.style.attrs |= ATTR_ITALIC,
                4 if group.get(1) == Some(0) => self.style.attrs &= !ATTR_UNDERLINE,
                4 | 21 => self.style.attrs |= ATTR_UNDERLINE,
                7 => self.style.attrs |= ATTR_INVERSE,
                8 => self.style.attrs |= ATTR_HIDDEN,
                9 => self.style.attrs |= ATTR_STRIKE,
                22 => self.style.attrs &= !(ATTR_BOLD | ATTR_DIM),
                23 => self.style.attrs &= !ATTR_ITALIC,
                24 => self.style.attrs &= !ATTR_UNDERLINE,
                27 => self.style.attrs &= !ATTR_INVERSE,
                28 => self.style.attrs &= !ATTR_HIDDEN,
                29 => self.style.attrs &= !ATTR_STRIKE,
                30..=37 => self.style.fg = TermColor::indexed((value - 30) as u8),
                39 => self.style.fg = TermColor::DEFAULT,
                40..=47 => self.style.bg = TermColor::indexed((value - 40) as u8),
                49 => self.style.bg = TermColor::DEFAULT,
                90..=97 => self.style.fg = TermColor::indexed((value - 90 + 8) as u8),
                100..=107 => self.style.bg = TermColor::indexed((value - 100 + 8) as u8),
                // 58 is the underline colour: parsed so its arguments are
                // not read as attributes, then dropped.
                38 | 48 | 58 => {
                    let mapped = if group.len() > 1 {
                        match usize::from(group.values[1]) {
                            5 => group.get(2).map(|n| TermColor::indexed(channel(n))),
                            2 => {
                                // `38:2:r:g:b` or `38:2:colourspace:r:g:b`.
                                let rgb = if group.len() >= 6 {
                                    Some((
                                        usize::from(group.values[3]),
                                        usize::from(group.values[4]),
                                        usize::from(group.values[5]),
                                    ))
                                } else if group.len() == 5 {
                                    Some((
                                        usize::from(group.values[2]),
                                        usize::from(group.values[3]),
                                        usize::from(group.values[4]),
                                    ))
                                } else {
                                    None
                                };
                                rgb.map(|(r, g, b)| {
                                    TermColor::rgb(channel(r), channel(g), channel(b))
                                })
                            }
                            _ => None,
                        }
                    } else {
                        match lead(i + 1) {
                            Some(5) => {
                                let mapped = lead(i + 2).map(|n| TermColor::indexed(channel(n)));
                                i += 2;
                                mapped
                            }
                            Some(2) => {
                                let mapped = match (lead(i + 2), lead(i + 3), lead(i + 4)) {
                                    (Some(r), Some(g), Some(b)) => {
                                        Some(TermColor::rgb(channel(r), channel(g), channel(b)))
                                    }
                                    _ => None,
                                };
                                i += 4;
                                mapped
                            }
                            _ => None,
                        }
                    };
                    if let Some(color) = mapped {
                        match value {
                            38 => self.style.fg = color,
                            48 => self.style.bg = color,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    pub fn resize(&mut self, columns: usize, rows: usize) {
        let columns = columns.max(1);
        let rows = rows.max(1);
        if (columns, rows) == (self.columns, self.rows) {
            return;
        }
        self.scrollback_epoch += 1;
        if self.alt_saved.is_none() && columns != self.columns {
            self.reflow_resize(columns, rows);
            return;
        }
        // If shrinking height below the cursor on primary screen, push top rows into scrollback.
        if rows < self.rows && self.alt_saved.is_none() && self.cursor.1 >= rows {
            let overflow = (self.cursor.1 + 1 - rows).min(self.lines.len());
            for _ in 0..overflow {
                let removed = self.lines.remove(0);
                self.push_scrollback(&removed.cells, removed.wrapped);
            }
            self.cursor.1 = self.cursor.1.saturating_sub(overflow);
        }
        let old = std::mem::take(&mut self.lines);
        self.lines = resize_rows(old, columns, rows, &mut self.next_version);
        self.columns = columns;
        self.rows = rows;
        self.reset_region();
        let old_columns = self.tab_stops.len();
        self.tab_stops.truncate(columns);
        self.tab_stops
            .extend((old_columns..columns).map(|c| c > 0 && c % 8 == 0));
        self.cursor.0 = self.cursor.0.min(columns - 1);
        self.cursor.1 = self.cursor.1.min(rows - 1);
        self.scroll_from_bottom = self.scroll_from_bottom.min(self.scrollback.len());
    }

    /// Reflows soft-wrapped lines across scrollback and primary screen when
    /// the column width changes, preserving logical cursor position.
    /// Keeps unwrapped or pure-ASCII scrollback lines compact instead of
    /// unpacking every row into `Vec<Cell>`.
    fn reflow_resize(&mut self, new_cols: usize, new_rows: usize) {
        enum LogicalLine {
            /// Unwrapped scrollback line that already fits in `new_cols`.
            Direct(Arc<ScrollLine>),
            Ascii(Vec<u8>),
            Styled(Vec<Cell>),
        }

        enum PhysicalRow {
            Scroll(Arc<ScrollLine>),
            Ascii(Box<[u8]>),
            Styled(Vec<Cell>),
        }

        fn ascii_to_cells(bytes: &[u8], pad_to: usize) -> Vec<Cell> {
            let mut cells = Vec::with_capacity(pad_to.max(bytes.len()));
            cells.extend(bytes.iter().map(|&b| Cell {
                character: b as char,
                ..Cell::default()
            }));
            cells.resize(pad_to, Cell::default());
            cells
        }

        fn promote_styled(current: &mut Option<LogicalLine>) -> &mut Vec<Cell> {
            match current {
                Some(LogicalLine::Styled(_)) => {}
                Some(LogicalLine::Ascii(bytes)) => {
                    let cells: Vec<Cell> = bytes
                        .iter()
                        .map(|&b| Cell {
                            character: b as char,
                            ..Cell::default()
                        })
                        .collect();
                    *current = Some(LogicalLine::Styled(cells));
                }
                Some(LogicalLine::Direct(_)) | None => {
                    *current = Some(LogicalLine::Styled(Vec::new()));
                }
            }
            match current {
                Some(LogicalLine::Styled(cells)) => cells,
                _ => unreachable!(),
            }
        }

        let sb_len = self.scrollback.len();
        let used_screen_rows = self
            .lines
            .iter()
            .rposition(|row| row.wrapped || row.cells.iter().any(|&c| c != Cell::default()))
            .map_or(0, |i| i + 1)
            .max(self.cursor.1 + 1)
            .min(self.lines.len());
        let cursor_phys_row = sb_len + self.cursor.1;
        let cursor_phys_col = self.cursor.0.min(self.columns);

        // 1. Reconstruct logical lines by joining consecutive `wrapped` physical rows.
        let mut logical_lines: Vec<LogicalLine> = Vec::with_capacity(sb_len + used_screen_rows);
        let mut current: Option<LogicalLine> = None;
        let mut cursor_logical: (usize, usize) = (0, 0);
        let mut cursor_recorded = false;

        // Scrollback rows are stored without their trailing spaces, which
        // are text when the line goes on in the next row.
        let wrap_width = self.columns;
        let old_scrollback = std::mem::take(&mut self.scrollback);
        let old_lines = std::mem::take(&mut self.lines);

        for entry in old_scrollback {
            if current.is_none() && !entry.wrapped && entry.line.len_trimmed() <= new_cols {
                logical_lines.push(LogicalLine::Direct(entry.line));
                continue;
            }
            let padding = if entry.wrapped {
                wrap_width.saturating_sub(entry.line.len_trimmed())
            } else {
                0
            };
            match &*entry.line {
                ScrollLine::Ascii(bytes) => match &mut current {
                    None => current = Some(LogicalLine::Ascii(bytes.to_vec())),
                    Some(LogicalLine::Ascii(buf)) => buf.extend_from_slice(bytes),
                    Some(LogicalLine::Styled(cells)) => {
                        cells.extend(bytes.iter().map(|&b| Cell {
                            character: b as char,
                            ..Cell::default()
                        }));
                    }
                    Some(LogicalLine::Direct(_)) => unreachable!(),
                },
                ScrollLine::Styled(cells) => {
                    promote_styled(&mut current).extend_from_slice(cells);
                }
            }
            match &mut current {
                Some(LogicalLine::Ascii(buf)) => buf.resize(buf.len() + padding, b' '),
                Some(LogicalLine::Styled(cells)) => {
                    cells.resize(cells.len() + padding, Cell::default());
                }
                Some(LogicalLine::Direct(_)) | None => {}
            }
            if !entry.wrapped
                && let Some(line) = current.take()
            {
                logical_lines.push(line);
            }
        }

        for (screen_idx, row) in old_lines.into_iter().take(used_screen_rows).enumerate() {
            let phys_idx = sb_len + screen_idx;
            if phys_idx == cursor_phys_row {
                let cur_len = match &current {
                    Some(LogicalLine::Ascii(buf)) => buf.len(),
                    Some(LogicalLine::Styled(cells)) => cells.len(),
                    Some(LogicalLine::Direct(_)) | None => 0,
                };
                cursor_logical = (logical_lines.len(), cur_len + cursor_phys_col);
                cursor_recorded = true;
            }
            let cells = &*row.cells;
            if row.wrapped {
                promote_styled(&mut current).extend_from_slice(cells);
            } else {
                let trim_len = cells
                    .iter()
                    .rposition(|&c| c != Cell::default())
                    .map_or(0, |i| i + 1);
                promote_styled(&mut current).extend_from_slice(&cells[..trim_len]);
                if let Some(line) = current.take() {
                    logical_lines.push(line);
                }
            }
        }
        if let Some(line) = current.take() {
            logical_lines.push(line);
        }
        if !cursor_recorded {
            cursor_logical = (logical_lines.len().saturating_sub(1), 0);
        }

        // 2. Re-wrap every logical line to `new_cols`.
        let mut physical: Vec<(PhysicalRow, bool)> = Vec::with_capacity(logical_lines.len());
        let mut new_cursor: (usize, usize) = (0, 0);

        for (line_idx, line) in logical_lines.into_iter().enumerate() {
            let is_cursor_line = line_idx == cursor_logical.0;
            let target_col = cursor_logical.1;

            match line {
                LogicalLine::Direct(scroll) => {
                    physical.push((PhysicalRow::Scroll(scroll), false));
                }
                LogicalLine::Ascii(bytes) => {
                    if bytes.is_empty() {
                        let row_idx = physical.len();
                        if is_cursor_line {
                            new_cursor = (target_col.min(new_cols - 1), row_idx);
                        }
                        physical.push((PhysicalRow::Ascii(Box::default()), false));
                        continue;
                    }
                    let start_row = physical.len();
                    let num_chunks = bytes.len().div_ceil(new_cols);
                    for (chunk_idx, chunk) in bytes.chunks(new_cols).enumerate() {
                        let wrapped = chunk_idx + 1 < num_chunks;
                        physical.push((
                            PhysicalRow::Ascii(chunk.to_vec().into_boxed_slice()),
                            wrapped,
                        ));
                    }
                    if is_cursor_line {
                        if target_col < bytes.len() {
                            new_cursor = (target_col % new_cols, start_row + target_col / new_cols);
                        } else {
                            let last_len = ((bytes.len() - 1) % new_cols) + 1;
                            let extra = target_col - bytes.len();
                            new_cursor = (
                                (last_len + extra).min(new_cols - 1),
                                start_row + num_chunks - 1,
                            );
                        }
                    }
                }
                LogicalLine::Styled(cells) => {
                    let mut cursor_placed = false;
                    if cells.is_empty() {
                        let row_idx = physical.len();
                        if is_cursor_line {
                            new_cursor = (target_col.min(new_cols - 1), row_idx);
                        }
                        physical.push((PhysicalRow::Ascii(Box::default()), false));
                        continue;
                    }

                    let mut row_cells = Vec::with_capacity(new_cols);
                    let mut i = 0usize;
                    while i < cells.len() {
                        if cells[i].character == WIDE_SPACER {
                            i += 1;
                            continue;
                        }
                        let is_wide = i + 1 < cells.len()
                            && cells[i + 1].character == WIDE_SPACER
                            && char_width(cells[i].character) == 2;
                        let w = if is_wide && new_cols >= 2 { 2 } else { 1 };

                        if row_cells.len() + w > new_cols && !row_cells.is_empty() {
                            // Short only when a wide character did not fit.
                            let spacer = Cell {
                                character: WIDE_SPACER,
                                ..Cell::default()
                            };
                            row_cells.resize(new_cols, spacer);
                            physical.push((PhysicalRow::Styled(row_cells), true));
                            row_cells = Vec::with_capacity(new_cols);
                        }
                        if is_cursor_line && !cursor_placed && target_col <= i {
                            new_cursor = (row_cells.len(), physical.len());
                            cursor_placed = true;
                        }
                        row_cells.push(cells[i]);
                        if is_wide {
                            if w == 2 {
                                row_cells.push(cells[i + 1]);
                            }
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    if is_cursor_line && !cursor_placed {
                        let extra = target_col.saturating_sub(cells.len());
                        let col = (row_cells.len() + extra).min(new_cols - 1);
                        new_cursor = (col, physical.len());
                    }
                    row_cells.resize(new_cols, Cell::default());
                    physical.push((PhysicalRow::Styled(row_cells), false));
                }
            }
        }

        // 3. Split physical rows into scrollback + visible screen.
        let total = physical.len();
        let screen_start = if total <= new_rows {
            0
        } else {
            (total - new_rows).min(new_cursor.1)
        };
        let screen_end = (screen_start + new_rows).min(total);

        let sb_slice_end = screen_start;
        let sb_slice_start = sb_slice_end.saturating_sub(MAX_SCROLLBACK);
        let mut iter = physical.into_iter();
        for _ in 0..sb_slice_start {
            let _ = iter.next();
        }
        let mut new_sb = VecDeque::with_capacity(sb_slice_end - sb_slice_start);
        let mut id = self.total_scrolled;
        for _ in sb_slice_start..sb_slice_end {
            if let Some((row, wrapped)) = iter.next() {
                let line = match row {
                    PhysicalRow::Scroll(scroll) => scroll,
                    PhysicalRow::Ascii(bytes) => {
                        let trim = bytes
                            .iter()
                            .rposition(|&b| b != b' ')
                            .map_or(0, |idx| idx + 1);
                        if trim == bytes.len() {
                            Arc::new(ScrollLine::Ascii(bytes))
                        } else {
                            Arc::new(ScrollLine::Ascii(bytes[..trim].to_vec().into_boxed_slice()))
                        }
                    }
                    PhysicalRow::Styled(cells) => Arc::new(ScrollLine::from_cells(&cells)),
                };
                new_sb.push_back(ScrollEntry { id, line, wrapped });
                id += 1;
            }
        }
        self.total_scrolled = id;
        self.scrollback = new_sb;

        let mut new_lines = Vec::with_capacity(new_rows);
        for _ in screen_start..screen_end {
            if let Some((row, wrapped)) = iter.next() {
                let cells = match row {
                    PhysicalRow::Scroll(scroll) => {
                        let mut c = scroll.to_cells_vec();
                        c.resize(new_cols, Cell::default());
                        c
                    }
                    PhysicalRow::Ascii(bytes) => ascii_to_cells(&bytes, new_cols),
                    PhysicalRow::Styled(cells) => cells,
                };
                let v = self.alloc_version();
                new_lines.push(ScreenRow {
                    cells: Arc::new(cells),
                    version: v,
                    wrapped,
                });
            }
        }
        while new_lines.len() < new_rows {
            let v = self.alloc_version();
            new_lines.push(ScreenRow::blank(new_cols, v));
        }

        self.lines = new_lines;
        self.columns = new_cols;
        self.rows = new_rows;
        self.reset_region();
        self.tab_stops = default_tab_stops(new_cols);
        self.cursor = (
            new_cursor.0.min(new_cols - 1),
            new_cursor.1.saturating_sub(screen_start).min(new_rows - 1),
        );
        self.scroll_from_bottom = self.scroll_from_bottom.min(self.scrollback.len());
    }

    fn is_line_wrapped(&self, abs_line: u64) -> bool {
        let oldest = self.oldest_abs_line();
        if abs_line < self.total_scrolled {
            if abs_line < oldest || self.alt_saved.is_some() {
                return false;
            }
            let idx = (abs_line - oldest) as usize;
            self.scrollback.get(idx).is_some_and(|e| e.wrapped)
        } else {
            let screen_idx = (abs_line - self.total_scrolled) as usize;
            self.lines.get(screen_idx).is_some_and(|r| r.wrapped)
        }
    }

    fn line_cells_char(&self, abs_line: u64, out: &mut String) -> bool {
        out.clear();
        let oldest = self.oldest_abs_line();
        if abs_line < self.total_scrolled {
            if abs_line < oldest || self.alt_saved.is_some() {
                return false;
            }
            let idx = (abs_line - oldest) as usize;
            let Some(entry) = self.scrollback.get(idx) else {
                return false;
            };
            entry.line.push_text_trimmed(self.columns, out);
            let pad = self.columns.saturating_sub(out.chars().count());
            for _ in 0..pad {
                out.push(' ');
            }
            true
        } else {
            let screen_idx = (abs_line - self.total_scrolled) as usize;
            let Some(row) = self.lines.get(screen_idx) else {
                return false;
            };
            for cell in row.cells.iter().take(self.columns) {
                out.push(cell.character);
            }
            true
        }
    }

    pub fn selected_text(&self, selection: Option<((u64, usize), (u64, usize))>) -> Option<String> {
        let (a, b) = selection?;
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let oldest = self.oldest_abs_line();
        let last_abs = self.total_scrolled + self.rows as u64 - 1;
        let start_line = start.0.max(oldest).min(last_abs);
        let end_line = end.0.max(oldest).min(last_abs);
        if start_line > end_line {
            return None;
        }
        let mut line_buf = String::with_capacity(self.columns);
        let mut out = String::new();
        for abs in start_line..=end_line {
            if !self.line_cells_char(abs, &mut line_buf) {
                continue;
            }
            let c0 = if abs == start.0 {
                start.1.min(self.columns.saturating_sub(1))
            } else {
                0
            };
            let c1 = if abs == end.0 {
                end.1.min(self.columns.saturating_sub(1))
            } else {
                self.columns.saturating_sub(1)
            };
            if c0 <= c1 {
                for ch in line_buf.chars().skip(c0).take(c1 - c0 + 1) {
                    out.push(ch);
                }
            }
            if abs != end_line && !self.is_line_wrapped(abs) {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
            }
        }
        out.retain(|c| c != WIDE_SPACER);
        Some(out.trim_end().to_owned())
    }

    /// Every match of `query` (case folded), oldest first, at most
    /// [`MAX_SEARCH_MATCHES`] (the newest ones).
    #[cfg(test)]
    pub fn find_matches(&self, query: &str) -> Vec<SearchMatch> {
        self.search(&mut SearchIndex::default(), query)
    }

    /// Like [`find_matches`](Self::find_matches), but scrollback lines
    /// already searched for the same query are taken from `index`, so
    /// output arriving while the find bar is open searches only the lines
    /// it added and the screen.
    pub fn search(&self, index: &mut SearchIndex, query: &str) -> Vec<SearchMatch> {
        if query.is_empty() {
            *index = SearchIndex::default();
            return Vec::new();
        }
        let needle: Vec<char> = query.chars().map(fold_case).collect();
        let oldest = self.oldest_abs_line();
        if index.needle != needle || index.epoch != self.scrollback_epoch {
            *index = SearchIndex {
                needle,
                epoch: self.scrollback_epoch,
                scanned_to: oldest,
                history: VecDeque::new(),
            };
        }
        while index.history.front().is_some_and(|m| m.abs_line < oldest) {
            index.history.pop_front();
        }
        // Scrollback lines no longer change, so each is searched once.
        let mut line_buf = String::with_capacity(self.columns);
        let mut chars: Vec<char> = Vec::with_capacity(self.columns);
        let scrollback_end = if self.alt_saved.is_some() {
            index.scanned_to
        } else {
            self.total_scrolled
        };
        let mut history = std::mem::take(&mut index.history);
        for abs in index.scanned_to.max(oldest)..scrollback_end {
            self.match_line(abs, &index.needle, &mut line_buf, &mut chars, &mut history);
            trim_front(&mut history, MAX_SEARCH_MATCHES);
        }
        index.scanned_to = index.scanned_to.max(scrollback_end);
        index.history = history;
        let mut screen = VecDeque::new();
        for abs in self.total_scrolled..self.total_scrolled + self.rows as u64 {
            self.match_line(abs, &index.needle, &mut line_buf, &mut chars, &mut screen);
        }
        let keep = MAX_SEARCH_MATCHES.saturating_sub(screen.len());
        let skip = index.history.len().saturating_sub(keep);
        index
            .history
            .iter()
            .skip(skip)
            .chain(screen.iter().take(MAX_SEARCH_MATCHES))
            .copied()
            .collect()
    }

    fn match_line(
        &self,
        abs: u64,
        needle: &[char],
        line_buf: &mut String,
        chars: &mut Vec<char>,
        out: &mut VecDeque<SearchMatch>,
    ) {
        if !self.line_cells_char(abs, line_buf) {
            return;
        }
        chars.clear();
        chars.extend(line_buf.chars().map(fold_case));
        let mut col = 0usize;
        while col + needle.len() <= chars.len() {
            if chars[col..col + needle.len()] == needle[..] {
                out.push_back(SearchMatch {
                    abs_line: abs,
                    start_col: col,
                    end_col: col + needle.len(),
                });
                col += needle.len();
            } else {
                col += 1;
            }
        }
    }
}

/// The most search matches kept, as in the text editor.
pub const MAX_SEARCH_MATCHES: usize = 10_000;

fn trim_front(matches: &mut VecDeque<SearchMatch>, max: usize) {
    let excess = matches.len().saturating_sub(max);
    matches.drain(..excess);
}

/// Scrollback matches found so far for one query (see
/// [`Terminal::search`]).
#[derive(Default)]
pub struct SearchIndex {
    needle: Vec<char>,
    epoch: u64,
    /// Scrollback lines before this one have been searched.
    scanned_to: u64,
    history: VecDeque<SearchMatch>,
}

/// Folds `c` for case-insensitive search: its lowercase form when that is
/// one character (so `É` finds `é`), else `c`, keeping one char a cell.
pub fn fold_case(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => c,
    }
}

/// `query` folded with [`fold_case`].
pub fn fold_query(query: &str) -> String {
    query.chars().map(fold_case).collect()
}

fn resize_rows(
    mut old: Vec<ScreenRow>,
    columns: usize,
    rows: usize,
    next_version: &mut u64,
) -> Vec<ScreenRow> {
    let mut out = Vec::with_capacity(rows);
    for row in old.drain(..).take(rows) {
        let mut cells = (*row.cells).clone();
        cells.resize(columns, Cell::default());
        let v = *next_version;
        *next_version = next_version.wrapping_add(1).max(1);
        out.push(ScreenRow {
            cells: Arc::new(cells),
            version: v,
            wrapped: row.wrapped,
        });
    }
    while out.len() < rows {
        let v = *next_version;
        *next_version = next_version.wrapping_add(1).max(1);
        out.push(ScreenRow::blank(columns, v));
    }
    out
}

/// A CSI parameter: decimal, saturating at 65535; empty or junk is 0.
fn parse_parameter(text: &str) -> usize {
    const MAX: usize = u16::MAX as usize;
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return 0;
    }
    text.bytes()
        .try_fold(0usize, |value, digit| {
            let value = value * 10 + usize::from(digit - b'0');
            (value <= MAX).then_some(value)
        })
        .unwrap_or(MAX)
}

fn default_tab_stops(columns: usize) -> Vec<bool> {
    (0..columns).map(|c| c > 0 && c % 8 == 0).collect()
}

/// Standard base64 (OSC 52); padding and whitespace optional.
fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &byte in input {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Terminal column width of `character`, after glibc `wcwidth`: 0 for
/// combining marks, 2 for East Asian wide and emoji presentation, else 1.
pub fn char_width(character: char) -> usize {
    const ZERO: &[(u32, u32)] = &[
        (0x0300, 0x036f),
        (0x0483, 0x0489),
        (0x0591, 0x05bd),
        (0x05bf, 0x05bf),
        (0x05c1, 0x05c2),
        (0x05c4, 0x05c5),
        (0x05c7, 0x05c7),
        (0x0610, 0x061a),
        (0x064b, 0x065f),
        (0x0670, 0x0670),
        (0x06d6, 0x06dc),
        (0x06df, 0x06e4),
        (0x0e31, 0x0e31),
        (0x0e34, 0x0e3a),
        (0x0e47, 0x0e4e),
        (0x1160, 0x11ff),
        (0x1ab0, 0x1aff),
        (0x1dc0, 0x1dff),
        (0x200b, 0x200f),
        (0x202a, 0x202e),
        (0x2060, 0x2064),
        (0x20d0, 0x20ff),
        (0xfe00, 0xfe0f),
        (0xfe20, 0xfe2f),
        (0xfeff, 0xfeff),
        (0xe0100, 0xe01ef),
    ];
    const WIDE: &[(u32, u32)] = &[
        (0x1100, 0x115f),
        (0x231a, 0x231b),
        (0x2329, 0x232a),
        (0x23e9, 0x23ec),
        (0x23f0, 0x23f0),
        (0x23f3, 0x23f3),
        (0x25fd, 0x25fe),
        (0x2614, 0x2615),
        (0x2648, 0x2653),
        (0x267f, 0x267f),
        (0x2693, 0x2693),
        (0x26a1, 0x26a1),
        (0x26aa, 0x26ab),
        (0x26bd, 0x26be),
        (0x26c4, 0x26c5),
        (0x26ce, 0x26ce),
        (0x26d4, 0x26d4),
        (0x26ea, 0x26ea),
        (0x26f2, 0x26f3),
        (0x26f5, 0x26f5),
        (0x26fa, 0x26fa),
        (0x26fd, 0x26fd),
        (0x2705, 0x2705),
        (0x270a, 0x270b),
        (0x2728, 0x2728),
        (0x274c, 0x274c),
        (0x274e, 0x274e),
        (0x2753, 0x2755),
        (0x2757, 0x2757),
        (0x2795, 0x2797),
        (0x27b0, 0x27b0),
        (0x27bf, 0x27bf),
        (0x2b1b, 0x2b1c),
        (0x2b50, 0x2b50),
        (0x2b55, 0x2b55),
        (0x2e80, 0x303e),
        (0x3041, 0x33ff),
        (0x3400, 0x4dbf),
        (0x4e00, 0x9fff),
        (0xa000, 0xa4cf),
        (0xa960, 0xa97f),
        (0xac00, 0xd7a3),
        (0xf900, 0xfaff),
        (0xfe10, 0xfe19),
        (0xfe30, 0xfe6f),
        (0xff00, 0xff60),
        (0xffe0, 0xffe6),
        (0x16fe0, 0x16fe4),
        (0x17000, 0x18cff),
        (0x1b000, 0x1b2ff),
        (0x1f004, 0x1f004),
        (0x1f0cf, 0x1f0cf),
        (0x1f18e, 0x1f18e),
        (0x1f191, 0x1f19a),
        (0x1f200, 0x1f251),
        (0x1f300, 0x1f320),
        (0x1f32d, 0x1f335),
        (0x1f337, 0x1f37c),
        (0x1f37e, 0x1f393),
        (0x1f3a0, 0x1f3ca),
        (0x1f3cf, 0x1f3d3),
        (0x1f3e0, 0x1f3f0),
        (0x1f3f4, 0x1f3f4),
        (0x1f3f8, 0x1f43e),
        (0x1f440, 0x1f440),
        (0x1f442, 0x1f4fc),
        (0x1f4ff, 0x1f53d),
        (0x1f54b, 0x1f54e),
        (0x1f550, 0x1f567),
        (0x1f57a, 0x1f57a),
        (0x1f595, 0x1f596),
        (0x1f5a4, 0x1f5a4),
        (0x1f5fb, 0x1f64f),
        (0x1f680, 0x1f6c5),
        (0x1f6cc, 0x1f6cc),
        (0x1f6d0, 0x1f6d2),
        (0x1f6d5, 0x1f6d7),
        (0x1f6dc, 0x1f6df),
        (0x1f6eb, 0x1f6ec),
        (0x1f6f4, 0x1f6fc),
        (0x1f7e0, 0x1f7eb),
        (0x1f7f0, 0x1f7f0),
        (0x1f90c, 0x1f93a),
        (0x1f93c, 0x1f945),
        (0x1f947, 0x1f9ff),
        (0x1fa70, 0x1faff),
        (0x20000, 0x2fffd),
        (0x30000, 0x3fffd),
    ];
    let cp = character as u32;
    if cp < 0x0300 {
        return 1;
    }
    let within = |table: &[(u32, u32)]| {
        table
            .binary_search_by(|&(lo, hi)| {
                if hi < cp {
                    std::cmp::Ordering::Less
                } else if lo > cp {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    };
    if within(ZERO) {
        0
    } else if within(WIDE) {
        2
    } else {
        1
    }
}

/// Maps DEC special graphics (`ESC ( 0`) to Unicode.
fn dec_line_drawing(character: char) -> char {
    match character {
        '`' => '◆',
        'a' => '▒',
        'f' => '°',
        'g' => '±',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        other => other,
    }
}

/// Parses an OSC 7 `file://host/path` URI into a local directory path.
fn parse_osc7_cwd(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    let raw_path = &rest[slash..];
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        let local_host = crystal_sys::route::hostname()
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok());
        if local_host
            .as_deref()
            .is_none_or(|local| !local.eq_ignore_ascii_case(host))
        {
            return None;
        }
    }
    let bytes = crystal_ui::dnd::percent_decode(raw_path)?;
    if bytes.is_empty() || bytes.contains(&0) {
        return None;
    }
    let path_str = String::from_utf8(bytes).ok()?;
    Some(PathBuf::from(path_str))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_stays_compact_and_scrollback_is_bounded_at_ten_thousand_lines() {
        assert_eq!(std::mem::size_of::<Cell>(), 16);

        let mut terminal = Terminal::new(80, 2);
        for i in 0..10_500 {
            terminal.feed(format!("line {i:05}\r\n").as_bytes());
        }
        assert_eq!(terminal.scrollback_len(), MAX_SCROLLBACK);
        assert!(matches!(
            terminal.scrollback.front().unwrap().line.as_ref(),
            ScrollLine::Ascii(_)
        ));
    }

    #[test]
    fn parses_cursor_sgr_256color_osc_and_alt_screen() {
        let mut terminal = Terminal::new(10, 2);
        terminal.feed(b"\x1b]0;bash - ~\x07one\n\r\x1b[31mred\x1b[0m\n\rnext");
        assert_eq!(terminal.title.as_deref(), Some("bash - ~"));
        assert_eq!(terminal.scrollback_len(), 1);
        assert_eq!(terminal.screen_cell(0, 0).character, 'r');
        assert_eq!(terminal.screen_cell(0, 0).fg, TermColor::indexed(1));
        assert_eq!(terminal.screen_cell(0, 1).character, 'n');

        // 256-color and truecolor SGR keep cursor intact and store exact colors.
        terminal.feed(b"\x1b[38;5;196;48;2;0;128;0mX\x1b[0m");
        assert_eq!(terminal.screen_cell(4, 1).fg, TermColor::indexed(196));
        assert_eq!(terminal.screen_cell(4, 1).bg, TermColor::rgb(0, 128, 0));

        // Alt screen saves and restores primary screen.
        terminal.feed(b"\x1b[?1049hALT");
        assert_eq!(terminal.screen_cell(0, 0).character, 'A');
        assert_eq!(terminal.scrollback_len(), 0);
        terminal.feed(b"\x1b[?1049l");
        assert_eq!(terminal.screen_cell(0, 0).character, 'r');
        assert_eq!(terminal.scrollback_len(), 1);

        // DECCKM (?1h/l) and mouse reporting (?1000h/l, ?1006h/l).
        assert!(!terminal.application_cursor_keys);
        assert_eq!(terminal.encode_mouse(0, 4, 2, true), None);
        terminal.feed(b"\x1b[?1h\x1b[?1000h\x1b[?1006h");
        assert!(terminal.application_cursor_keys);
        assert!(terminal.mouse_reporting);
        assert!(terminal.mouse_sgr);
        assert_eq!(
            terminal.encode_mouse(0, 4, 2, true),
            Some(b"\x1b[<0;5;3M".to_vec())
        );
        assert_eq!(
            terminal.encode_mouse(0, 4, 2, false),
            Some(b"\x1b[<0;5;3m".to_vec())
        );
        terminal.feed(b"\x1b[?1006l");
        assert_eq!(
            terminal.encode_mouse(0, 4, 2, true),
            Some(vec![0x1b, b'[', b'M', 32, 37, 35])
        );
        terminal.feed(b"\x1b[?1l\x1b[?1000l");
        assert!(!terminal.application_cursor_keys);
        assert!(!terminal.mouse_reporting);

        terminal.feed(b"\x1b[2J");
        assert!(
            terminal
                .lines
                .iter()
                .all(|row| row.cells.iter().all(|c| *c == Cell::default()))
        );
    }

    #[test]
    fn search_reuses_scrollback_matches_folds_unicode_and_caps() {
        let mut terminal = Terminal::new(12, 2);
        let mut index = SearchIndex::default();
        terminal.feed("Été\r\nété\r\n".as_bytes());
        assert_eq!(terminal.search(&mut index, "ÉTÉ").len(), 2);
        let scanned = index.scanned_to;
        assert_eq!(scanned, terminal.total_scrolled);
        terminal.feed("x été\r\n".as_bytes());
        let hits = terminal.search(&mut index, "ÉTÉ");
        assert_eq!(hits.len(), 3);
        assert_eq!(hits, terminal.find_matches("été"));
        // Erasing scrollback forgets what was found there; the screen's
        // \u{201c}x été\u{201d} stays.
        terminal.feed(b"\x1b[3J");
        assert_eq!(terminal.search(&mut index, "été").len(), 1);
        // A flood keeps only the newest matches.
        let mut flood = Terminal::new(4, 2);
        for _ in 0..(MAX_SEARCH_MATCHES / 4 + 10) {
            flood.feed(b"aaaa\r\n");
        }
        let mut index = SearchIndex::default();
        let hits = flood.search(&mut index, "a");
        assert_eq!(hits.len(), MAX_SEARCH_MATCHES);
        assert_eq!(hits.last().unwrap().abs_line, flood.total_scrolled);
    }

    #[test]
    fn hyperlink_text_is_the_linked_run() {
        let mut terminal = Terminal::new(30, 2);
        terminal.feed(b"see \x1b]8;;https://a.example\x1b\\docs\x1b]8;;\x1b\\ now");
        assert_eq!(
            terminal.hyperlink_text_at_abs(0, 5).as_deref(),
            Some("docs")
        );
        assert_eq!(terminal.hyperlink_text_at_abs(0, 1), None);
    }

    #[test]
    fn extracts_multiline_selection_and_finds_across_scrollback() {
        let mut terminal = Terminal::new(8, 2);
        terminal.feed(b"alpha\r\nbeta\r\ngamma");
        assert_eq!(terminal.scrollback_len(), 1);
        assert_eq!(
            terminal.selected_text(Some(((0, 0), (1, 3)))).as_deref(),
            Some("alpha\nbeta")
        );
        let hits = terminal.find_matches("MA");
        assert_eq!(
            hits,
            vec![SearchMatch {
                abs_line: 2,
                start_col: 3,
                end_col: 5,
            }]
        );
    }

    fn row_text(terminal: &Terminal, row: usize) -> String {
        terminal.lines[row]
            .cells
            .iter()
            .map(|c| c.character)
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn scroll_region_scrolls_only_inside_margins() {
        // htop-style: header on row 0, list in rows 1..=3, footer on row 4.
        let mut terminal = Terminal::new(10, 5);
        terminal.feed(b"\x1b[?1049hHEAD\x1b[2;1Ha\x1b[3;1Hb\x1b[4;1Hc\x1b[5;1HFOOT");
        // Scroll the list up one (indn) and write the new bottom row.
        terminal.feed(b"\x1b[2;4r\x1b[4;1H\x1b[S\x1b[4;1Hd\x1b[1;5r");
        let rows: Vec<_> = (0..5).map(|r| row_text(&terminal, r)).collect();
        assert_eq!(rows, ["HEAD", "b", "c", "d", "FOOT"]);
        // Scroll back down (rin) and via RI at the top margin.
        terminal.feed(b"\x1b[2;4r\x1b[T\x1b[2;1Ha\x1b[2;1H\x1bMz\x1b[r");
        let rows: Vec<_> = (0..5).map(|r| row_text(&terminal, r)).collect();
        assert_eq!(rows, ["HEAD", "z", "a", "b", "FOOT"]);
        // Linefeed at the bottom margin scrolls only the region.
        terminal.feed(b"\x1b[2;4r\x1b[4;1H\ny\x1b[r");
        let rows: Vec<_> = (0..5).map(|r| row_text(&terminal, r)).collect();
        assert_eq!(rows, ["HEAD", "a", "b", "y", "FOOT"]);
        // IL/DL stay within the region.
        terminal.feed(b"\x1b[2;4r\x1b[2;1H\x1b[M\x1b[r");
        let rows: Vec<_> = (0..5).map(|r| row_text(&terminal, r)).collect();
        assert_eq!(rows, ["HEAD", "b", "y", "", "FOOT"]);
        assert_eq!(terminal.scrollback_len(), 0);
    }

    #[test]
    fn escape_inside_an_osc_starts_a_new_sequence() {
        let mut terminal = Terminal::new(10, 3);
        terminal.feed(b"\x1b]0;title\x1b[31mR");
        assert_eq!(row_text(&terminal, 0), "R");
        assert_eq!(terminal.screen_cell(0, 0).fg, TermColor::indexed(1));
    }

    #[test]
    fn escape_inside_an_ignored_string_starts_a_new_sequence() {
        let mut terminal = Terminal::new(10, 3);
        terminal.feed(b"\x1bPq\x1b[31mR");
        assert_eq!(row_text(&terminal, 0), "R");
        assert_eq!(terminal.screen_cell(0, 0).fg, TermColor::indexed(1));
        terminal.feed(b"\x1bPq\x1b\\S");
        assert_eq!(row_text(&terminal, 0), "RS");
    }

    #[test]
    fn double_escape_restarts_the_sequence() {
        let mut terminal = Terminal::new(10, 3);
        terminal.feed(b"\x1b]0;t\x1b\x1b[31mR");
        assert_eq!(row_text(&terminal, 0), "R");
        assert_eq!(terminal.screen_cell(0, 0).fg, TermColor::indexed(1));
    }

    #[test]
    fn huge_parameters_saturate_instead_of_overflowing() {
        let mut terminal = Terminal::new(10, 3);
        terminal.feed(b"abcdefghij\x1b[1;6H\x1b[18446744073709551615X");
        assert_eq!(row_text(&terminal, 0), "abcde");
        terminal.feed(b"\x1b[99999999999999999999999C\x1b[18446744073709551615B");
        assert_eq!(terminal.visible_cursor(), Some((9, 2)));
        terminal.feed(b"\x1b[38;2;99999999999999999999;0;0mR");
        assert_eq!(terminal.screen_cell(9, 2).fg, TermColor::rgb(255, 0, 0));
    }

    #[test]
    fn repeat_save_restore_bce_and_line_drawing() {
        let mut terminal = Terminal::new(10, 3);
        terminal.feed(b"-\x1b[4b");
        assert_eq!(row_text(&terminal, 0), "-----");
        terminal.feed(b"\x1b7\x1b[3;3HX\x1b8Y");
        assert_eq!(row_text(&terminal, 0), "-----Y");
        assert_eq!(terminal.screen_cell(2, 2).character, 'X');
        terminal.feed(b"\x1b[44m\x1b[2;1H\x1b[K\x1b[0m");
        assert!((0..10).all(|c| terminal.screen_cell(c, 1).bg == TermColor::indexed(4)));
        terminal.feed(b"\x1b[3;1H\x1b(0tqx\x1b(Bq");
        assert_eq!(row_text(&terminal, 2), "├─│q");
        // Full-screen scrolling on the primary screen still feeds scrollback.
        terminal.feed(b"\x1b[3;1H\n\n");
        assert_eq!(terminal.scrollback_len(), 2);
    }

    #[test]
    fn answers_device_queries_and_tracks_modes() {
        let mut terminal = Terminal::new(10, 5);
        terminal.feed(b"\x1b[3;4H\x1b[6n\x1b[c\x1b[>c\x1b[5n");
        assert_eq!(
            terminal.take_responses(),
            b"\x1b[3;4R\x1b[?62;22c\x1b[>1;10;0c\x1b[0n".to_vec()
        );
        terminal.feed(b"\x1b[?2004h\x1b[?1004h\x1b[?1002h\x1b[?2004$p\x1b[?9999$p");
        assert!(terminal.bracketed_paste && terminal.focus_events && terminal.mouse_motion);
        assert_eq!(
            terminal.take_responses(),
            b"\x1b[?2004;1$y\x1b[?9999;0$y".to_vec()
        );
        terminal.feed(b"\x1b[?1000l\x1b[5 q");
        assert!(!terminal.mouse_reporting && !terminal.mouse_motion);
        assert_eq!(terminal.cursor_shape, CursorShape::Bar);
        terminal.feed(b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(terminal.clipboard_request.as_deref(), Some("hello"));
    }

    #[test]
    fn prefixed_csi_and_colon_sgr_do_not_corrupt_style() {
        let mut terminal = Terminal::new(10, 2);
        // vim's modifyOtherKeys request is not SGR 4;1.
        terminal.feed(b"\x1b[>4;1mA");
        assert_eq!(terminal.screen_cell(0, 0).attrs, 0);
        // Curly underline and colon truecolour.
        terminal.feed(b"\x1b[4:3;38:2::255:0:0mB\x1b[4:0mC");
        let b = terminal.screen_cell(1, 0);
        assert_ne!(b.attrs & ATTR_UNDERLINE, 0);
        assert_eq!(b.fg, TermColor::rgb(255, 0, 0));
        assert_eq!(terminal.screen_cell(2, 0).attrs & ATTR_UNDERLINE, 0);
        // Underline colour arguments are not attributes (2 would be dim).
        terminal.feed(b"\x1b[0;58;2;0;0;255mD");
        assert_eq!(terminal.screen_cell(3, 0).attrs, 0);
        terminal.feed(b"\x1b[9;3mE\x1b[29;23mF");
        assert_eq!(terminal.screen_cell(4, 0).attrs, ATTR_STRIKE | ATTR_ITALIC);
        assert_eq!(terminal.screen_cell(5, 0).attrs, 0);
        // DCS/APC payloads and `ESC % G` print nothing.
        terminal.feed(b"\x1bP+q544e\x1b\\\x1b_Gf=1\x1b\\\x1b%GZ");
        assert_eq!(terminal.screen_cell(6, 0).character, 'Z');
    }

    #[test]
    fn wide_characters_take_two_cells_and_tab_stops_move() {
        let mut terminal = Terminal::new(6, 2);
        terminal.feed("a漢b\u{301}c".as_bytes());
        assert_eq!(row_text(&terminal, 0).replace(WIDE_SPACER, "_"), "a漢_bc");
        assert_eq!(terminal.cursor, (5, 0));
        // A wide character never straddles the right margin.
        terminal.feed("字".as_bytes());
        assert_eq!(terminal.screen_cell(0, 1).character, '字');
        // Overwriting half of a wide character blanks the other half.
        terminal.feed(b"\x1b[1;3Hx");
        assert_eq!(terminal.screen_cell(1, 0).character, ' ');
        assert_eq!(
            terminal.selected_text(Some(((1, 0), (1, 1)))).as_deref(),
            Some("字")
        );

        let mut terminal = Terminal::new(20, 1);
        terminal.feed(b"\tA\x1b[3g\x1b[1;4H\x1bH\x1b[G\tB\x1b[ZC");
        assert_eq!(terminal.screen_cell(8, 0).character, 'A');
        assert_eq!(terminal.screen_cell(3, 0).character, 'C');
        // Insert mode shifts the rest of the line.
        let mut terminal = Terminal::new(6, 1);
        terminal.feed(b"abc\x1b[G\x1b[4hX\x1b[4lY");
        assert_eq!(row_text(&terminal, 0), "XYbc");
    }

    #[test]
    fn resolves_256_color_and_truecolor_accurately() {
        let ansi = [0xff11_1111u32; 16];
        assert_eq!(TermColor::DEFAULT.resolve(&ansi), None);
        assert_eq!(TermColor::indexed(3).resolve(&ansi), Some(0xff11_1111));
        // xterm 256 color 196 is pure red (5,0,0 -> 255,0,0).
        assert_eq!(TermColor::indexed(196).resolve(&ansi), Some(0xffff_0000));
        // xterm grayscale 232 is (8,8,8), 255 is (238,238,238).
        assert_eq!(TermColor::indexed(232).resolve(&ansi), Some(0xff08_0808));
        assert_eq!(TermColor::indexed(255).resolve(&ansi), Some(0xffee_eeee));
        // 24-bit RGB truecolor.
        assert_eq!(
            TermColor::rgb(0x12, 0x34, 0x56).resolve(&ansi),
            Some(0xff12_3456)
        );
    }

    #[test]
    fn parses_osc7_cwd_and_osc8_hyperlinks() {
        let mut terminal = Terminal::new(20, 3);
        terminal.feed(b"\x1b]7;file://localhost/tmp/my%20dir\x07");
        assert_eq!(
            terminal.cwd.as_deref(),
            Some(std::path::Path::new("/tmp/my dir"))
        );
        // Remote host is ignored.
        terminal.feed(b"\x1b]7;file://other-host.example/etc\x07");
        assert_eq!(
            terminal.cwd.as_deref(),
            Some(std::path::Path::new("/tmp/my dir"))
        );

        // OSC 8 hyperlink survives SGR 0 reset until closed with empty URI.
        terminal
            .feed(b"\x1b]8;id=1;https://example.com\x07hi \x1b[31mred\x1b[0m!\x1b]8;;\x07 plain");
        assert_eq!(terminal.hyperlink_at_abs(0, 0), Some("https://example.com"));
        assert_eq!(terminal.hyperlink_at_abs(0, 6), Some("https://example.com"));
        assert_eq!(terminal.hyperlink_at_abs(0, 8), None);
    }

    #[test]
    fn reflows_wrapped_lines_on_resize_and_joins_wrapped_selection() {
        let mut terminal = Terminal::new(10, 4);
        terminal.feed(b"abcdefghijklmno\r\nend");
        assert_eq!(row_text(&terminal, 0), "abcdefghij");
        assert_eq!(row_text(&terminal, 1), "klmno");
        assert_eq!(row_text(&terminal, 2), "end");
        assert!(terminal.lines[0].wrapped);
        assert!(!terminal.lines[1].wrapped);
        // Selection across a soft wrap does not insert a newline.
        assert_eq!(
            terminal.selected_text(Some(((0, 0), (2, 2)))).as_deref(),
            Some("abcdefghijklmno\nend")
        );

        // Narrow to 5 columns: "abcdefghijklmno" wraps into 3 rows, "end" on row 3.
        terminal.resize(5, 4);
        assert_eq!(row_text(&terminal, 0), "abcde");
        assert_eq!(row_text(&terminal, 1), "fghij");
        assert_eq!(row_text(&terminal, 2), "klmno");
        assert_eq!(row_text(&terminal, 3), "end");
        assert_eq!(terminal.cursor, (3, 3));

        // Widen to 20 columns: unwraps back onto a single row!
        terminal.resize(20, 4);
        assert_eq!(row_text(&terminal, 0), "abcdefghijklmno");
        assert_eq!(row_text(&terminal, 1), "end");
        assert!(!terminal.lines[0].wrapped);
        assert_eq!(terminal.cursor, (3, 1));
    }

    #[test]
    fn leaving_the_alternate_screen_reflows_the_saved_one() {
        let screen = |terminal: &Terminal| -> Vec<String> {
            (0..terminal.rows).map(|r| row_text(terminal, r)).collect()
        };
        let output = b"one\r\ntwo\r\nthree four\r\nfive\r\n$ vi";
        // The same resizes on and off the alternate screen end the same.
        for sizes in [&[(12, 2)][..], &[(5, 3)], &[(5, 3), (20, 4)], &[(12, 9)]] {
            let mut visible = Terminal::new(12, 5);
            let mut hidden = Terminal::new(12, 5);
            visible.feed(output);
            hidden.feed(output);
            hidden.feed(b"\x1b[?1049hfull screen");
            for &(columns, rows) in sizes {
                hidden.resize(columns, rows);
            }
            let &(columns, rows) = sizes.last().unwrap();
            visible.resize(columns, rows);
            hidden.feed(b"\x1b[?1049l");
            assert_eq!(screen(&hidden), screen(&visible), "{sizes:?}");
            assert_eq!(hidden.cursor, visible.cursor, "{sizes:?}");
            assert_eq!(hidden.scrollback_len(), visible.scrollback_len());
            assert!(row_text(&hidden, hidden.cursor.1).ends_with("vi"));
        }
        let mut terminal = Terminal::new(12, 5);
        terminal.feed(output);
        terminal.feed(b"\x1b[?1049h");
        terminal.resize(12, 2);
        terminal.feed(b"\x1b[?1049l");
        assert_eq!(screen(&terminal), ["five", "$ vi"]);
        assert_eq!(terminal.scrollback_len(), 3);
        assert_eq!(terminal.find_matches("one").len(), 1);
    }

    #[test]
    fn spaces_at_the_wrap_column_survive_scrollback() {
        let mut terminal = Terminal::new(4, 2);
        terminal.feed(b"foo bar baz\r\n\x1b[31mred\x1b[m ink\r\nx\r\ny");
        assert_eq!(terminal.scrollback_len(), 5);
        // Stored compactly, copied with the space.
        assert_eq!(terminal.scrollback[0].line.len_trimmed(), 3);
        let all = |terminal: &Terminal| {
            let last = terminal.total_scrolled + terminal.rows as u64 - 1;
            let end = terminal.columns - 1;
            terminal.selected_text(Some(((terminal.oldest_abs_line(), 0), (last, end))))
        };
        let text = "foo bar baz\nred ink\nx\ny";
        assert_eq!(all(&terminal).as_deref(), Some(text));
        for columns in [20, 3, 7, 4, 30] {
            terminal.resize(columns, 2);
            assert_eq!(all(&terminal).as_deref(), Some(text), "{columns} columns");
        }
        assert_eq!(terminal.find_matches("bar baz").len(), 1);
        assert_eq!(terminal.find_matches("red ink").len(), 1);
    }

    #[test]
    fn the_cell_a_wide_character_leaves_at_the_edge_is_not_text() {
        let text = "漢字漢字漢字 b漢";
        for columns in [3, 4, 5, 7] {
            let mut terminal = Terminal::new(columns, 2);
            terminal.feed(text.as_bytes());
            terminal.feed(b"\r\n\r\n\r\n");
            terminal.resize(5, 2);
            terminal.resize(30, 2);
            assert_eq!(
                terminal.selected_text(Some(((terminal.oldest_abs_line(), 0), (u64::MAX, 0)))),
                Some(text.to_owned()),
                "{columns} columns"
            );
        }
    }

    #[test]
    fn erase_saved_lines_keeps_the_screen() {
        let mut terminal = Terminal::new(8, 2);
        terminal.feed(b"gone\r\nkept\r\n$ ");
        terminal.feed(b"\x1b[3J");
        assert_eq!(terminal.scrollback_len(), 0);
        assert_eq!(row_text(&terminal, 0), "kept");
        assert_eq!(row_text(&terminal, 1), "$");
        assert_eq!(terminal.cursor, (2, 1));
    }

    #[test]
    fn arbitrary_output_and_resizes_never_panic() {
        const PIECES: &[&[u8]] = &[
            b"\x1b[",
            b"\x1b]",
            b"\x1b",
            b"\x1bP",
            b"\x07",
            b"\x1b\\",
            b";",
            b":",
            b"?",
            b">",
            b"0",
            b"1",
            b"5",
            b"9",
            b"65535",
            b"99999999",
            b"A",
            b"B",
            b"C",
            b"D",
            b"H",
            b"J",
            b"K",
            b"L",
            b"M",
            b"P",
            b"@",
            b"X",
            b"S",
            b"T",
            b"b",
            b"r",
            b"s",
            b"u",
            b"m",
            b"h",
            b"l",
            b"g",
            b"I",
            b"Z",
            b"n",
            b"c",
            b"$p",
            b" q",
            b"!p",
            b"1049",
            b"47",
            b"2026",
            b"38;5;",
            b"38:2::",
            b"48;2;",
            b"4h",
            b"8;;http://x",
            b"7;file:///tmp",
            b"52;c;aGk=",
            b"\r",
            b"\n",
            b"\t",
            b"\x08",
            b"x",
            b"\xe4\xb8\xad",
            b"\xf0\x9f\x98\x80",
            b"\xcc\x81",
            b"\xff",
            b"\xc3",
            b"\x1b(0",
            b"q",
            b"\x1bM",
            b"\x1bD",
            b"\x1bE",
            b"\x1b7",
            b"\x1b8",
            b"\x1bc",
            b"\x1bH",
            b"\x18",
        ];
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..200 {
            let mut terminal = Terminal::new(1 + (next() % 12) as usize, 1 + (next() % 6) as usize);
            for _ in 0..400 {
                let roll = next();
                if roll % 37 == 0 {
                    terminal.resize((next() % 14) as usize, (next() % 8) as usize);
                }
                let piece = PIECES[(roll as usize >> 8) % PIECES.len()];
                terminal.feed(piece);
            }
            let _ = terminal.visible_rows();
            let _ = terminal.selected_text(Some(((0, 0), (u64::MAX, usize::MAX))));
            let _ = terminal.find_matches("x");
            let _ = terminal.take_responses();
        }
    }
}
