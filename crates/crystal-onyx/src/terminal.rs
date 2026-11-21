//! Bounded VT/ANSI terminal state machine with compact 10,000-line
//! scrollback, per-row change versions, selection extraction, and search.

use std::collections::VecDeque;
use std::sync::Arc;

/// Maximum retained scrollback lines per terminal tab.
pub const MAX_SCROLLBACK: usize = 10_000;

/// Sentinel foreground/background index meaning "use adaptive default color".
pub const DEFAULT_COLOR: u8 = 255;

pub const ATTR_BOLD: u8 = 1 << 0;
pub const ATTR_INVERSE: u8 = 1 << 1;
pub const ATTR_DIM: u8 = 1 << 2;

/// Single terminal character cell (8 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub character: char,
    pub fg: u8,
    pub bg: u8,
    pub attrs: u8,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            character: ' ',
            fg: DEFAULT_COLOR,
            bg: DEFAULT_COLOR,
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
            c.fg == DEFAULT_COLOR
                && c.bg == DEFAULT_COLOR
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
}

#[derive(Clone, Debug)]
struct ScreenRow {
    cells: Arc<Vec<Cell>>,
    version: u64,
}

impl ScreenRow {
    fn blank(columns: usize, version: u64) -> Self {
        Self {
            cells: Arc::new(vec![Cell::default(); columns]),
            version,
        }
    }
}

#[derive(Clone, Debug)]
struct SavedScreen {
    lines: Vec<ScreenRow>,
    cursor: (usize, usize),
    style: Cell,
}

enum ParseState {
    Ground,
    Escape,
    Charset,
    Csi(Vec<u8>),
    Osc(Vec<u8>),
    OscEsc(Vec<u8>),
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
    style: Cell,
    state: ParseState,
    scrollback: VecDeque<ScrollEntry>,
    scroll_from_bottom: usize,
    pub title: Option<String>,
    pub title_changed: bool,
    utf8: Vec<u8>,
    next_version: u64,
    total_scrolled: u64,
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
            style: Cell::default(),
            state: ParseState::Ground,
            scrollback: VecDeque::new(),
            scroll_from_bottom: 0,
            title: None,
            title_changed: false,
            utf8: Vec::with_capacity(4),
            next_version,
            total_scrolled: 0,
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
        let cells = Arc::make_mut(&mut self.lines[row].cells);
        cells.resize(cols, Cell::default());
        cells.fill(Cell::default());
        self.lines[row].version = v;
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
                let entry = &self.scrollback[sb_idx];
                out.push(VisibleRow {
                    abs_line: entry.id,
                    version: 0,
                    cells: RowCells::Scroll(Arc::clone(&entry.line)),
                });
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
                    b'\n' => self.newline(),
                    8 => self.cursor.0 = self.cursor.0.saturating_sub(1),
                    b'\t' => self.cursor.0 = ((self.cursor.0 / 8 + 1) * 8).min(self.columns - 1),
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
                        b'[' => ParseState::Csi(Vec::new()),
                        b']' => ParseState::Osc(Vec::new()),
                        b'(' | b')' | b'*' | b'+' => ParseState::Charset,
                        b'M' => {
                            if self.cursor.1 > 0 {
                                self.cursor.1 -= 1;
                            } else {
                                self.insert_lines(0, 1);
                            }
                            ParseState::Ground
                        }
                        _ => ParseState::Ground,
                    };
                }
                ParseState::Charset => {
                    self.state = ParseState::Ground;
                }
                ParseState::Csi(sequence) if (0x40..=0x7e).contains(&byte) => {
                    let parameters = std::mem::take(sequence);
                    self.state = ParseState::Ground;
                    self.csi(&parameters, byte);
                }
                ParseState::Csi(sequence) if sequence.len() < 64 => sequence.push(byte),
                ParseState::Csi(_) => self.state = ParseState::Ground,
                ParseState::Osc(buf) => {
                    if byte == 0x07 {
                        let payload = std::mem::take(buf);
                        self.state = ParseState::Ground;
                        self.osc(&payload);
                    } else if byte == 0x1b {
                        let payload = std::mem::take(buf);
                        self.state = ParseState::OscEsc(payload);
                    } else if buf.len() < 256 {
                        buf.push(byte);
                    }
                }
                ParseState::OscEsc(buf) => {
                    let payload = std::mem::take(buf);
                    self.state = ParseState::Ground;
                    if byte == b'\\' {
                        self.osc(&payload);
                    }
                }
            }
        }
    }

    fn osc(&mut self, bytes: &[u8]) {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return;
        };
        let title_raw = text
            .strip_prefix("0;")
            .or_else(|| text.strip_prefix("2;"))
            .map(str::trim);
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
        if self.cursor.0 >= self.columns {
            self.cursor.0 = 0;
            self.newline();
        }
        let col = self.cursor.0;
        let row = self.cursor.1;
        let cell = Cell {
            character,
            ..self.style
        };
        self.touch_row(row)[col] = cell;
        self.cursor.0 += 1;
    }

    fn newline(&mut self) {
        if self.cursor.1 + 1 < self.rows {
            self.cursor.1 += 1;
        } else {
            if self.alt_saved.is_none() {
                let id = self.total_scrolled;
                let line = Arc::new(ScrollLine::from_cells(&self.lines[0].cells));
                self.scrollback.push_back(ScrollEntry { id, line });
                if self.scrollback.len() > MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
                self.total_scrolled += 1;
                if self.scroll_from_bottom > 0 {
                    self.scroll_from_bottom =
                        (self.scroll_from_bottom + 1).min(self.scrollback.len());
                }
            }
            let recycled = self.lines.remove(0);
            let _ = recycled;
            let v = self.alloc_version();
            self.lines.push(ScreenRow::blank(self.columns, v));
        }
    }

    fn insert_lines(&mut self, at: usize, count: usize) {
        if at >= self.rows || count == 0 {
            return;
        }
        let count = count.min(self.rows - at);
        for _ in 0..count {
            self.lines.pop();
            let v = self.alloc_version();
            self.lines.insert(at, ScreenRow::blank(self.columns, v));
        }
    }

    fn delete_lines(&mut self, at: usize, count: usize) {
        if at >= self.rows || count == 0 {
            return;
        }
        let count = count.min(self.rows - at);
        for _ in 0..count {
            self.lines.remove(at);
            let v = self.alloc_version();
            self.lines.push(ScreenRow::blank(self.columns, v));
        }
    }

    fn csi(&mut self, bytes: &[u8], final_byte: u8) {
        let text = std::str::from_utf8(bytes).unwrap_or("");
        let private = text.starts_with('?');
        let cleaned = text.trim_start_matches(['?', '>', ' ']);
        let parameters = if cleaned.is_empty() {
            Vec::new()
        } else {
            cleaned
                .split(';')
                .map(|value| value.parse::<usize>().unwrap_or(0))
                .collect::<Vec<_>>()
        };
        let parameter = |index: usize, default: usize| {
            parameters
                .get(index)
                .copied()
                .filter(|value| *value != 0)
                .unwrap_or(default)
        };
        match final_byte {
            b'A' => self.cursor.1 = self.cursor.1.saturating_sub(parameter(0, 1)),
            b'B' => self.cursor.1 = (self.cursor.1 + parameter(0, 1)).min(self.rows - 1),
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
                let col = self.cursor.0.min(self.columns);
                let row = self.cursor.1;
                match mode {
                    0 => {
                        self.touch_row(row)[col..].fill(Cell::default());
                        for r in (row + 1)..self.rows {
                            self.clear_row(r);
                        }
                    }
                    1 => {
                        for r in 0..row {
                            self.clear_row(r);
                        }
                        let end = (col + 1).min(self.columns);
                        self.touch_row(row)[..end].fill(Cell::default());
                    }
                    2 => {
                        for r in 0..self.rows {
                            self.clear_row(r);
                        }
                        self.cursor = (0, 0);
                    }
                    3 => {
                        for r in 0..self.rows {
                            self.clear_row(r);
                        }
                        self.scrollback.clear();
                        self.scroll_from_bottom = 0;
                    }
                    _ => {}
                }
            }
            b'K' => {
                let mode = parameters.first().copied().unwrap_or(0);
                let col = self.cursor.0.min(self.columns);
                let row = self.cursor.1;
                match mode {
                    0 => self.touch_row(row)[col..].fill(Cell::default()),
                    1 => {
                        let end = (col + 1).min(self.columns);
                        self.touch_row(row)[..end].fill(Cell::default());
                    }
                    2 => self.clear_row(row),
                    _ => {}
                }
            }
            b'P' => {
                let n = parameter(0, 1);
                let col = self.cursor.0.min(self.columns);
                let cols = self.columns;
                let row = self.touch_row(self.cursor.1);
                let count = n.min(cols - col);
                row.copy_within(col + count..cols, col);
                row[cols - count..cols].fill(Cell::default());
            }
            b'@' => {
                let n = parameter(0, 1);
                let col = self.cursor.0.min(self.columns);
                let cols = self.columns;
                let row = self.touch_row(self.cursor.1);
                let count = n.min(cols - col);
                row.copy_within(col..cols - count, col + count);
                row[col..col + count].fill(Cell::default());
            }
            b'X' => {
                let n = parameter(0, 1);
                let col = self.cursor.0.min(self.columns);
                let end = (col + n).min(self.columns);
                self.touch_row(self.cursor.1)[col..end].fill(Cell::default());
            }
            b'L' => self.insert_lines(self.cursor.1, parameter(0, 1)),
            b'M' => self.delete_lines(self.cursor.1, parameter(0, 1)),
            b'm' => self.sgr(&parameters),
            b'h' if private => {
                for &p in &parameters {
                    match p {
                        1 => self.application_cursor_keys = true,
                        25 => self.cursor_visible = true,
                        1000 | 1002 | 1003 => self.mouse_reporting = true,
                        1006 => self.mouse_sgr = true,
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
                            self.alt_saved = Some(SavedScreen {
                                lines: saved_lines,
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
                for &p in &parameters {
                    match p {
                        1 => self.application_cursor_keys = false,
                        25 => self.cursor_visible = false,
                        1000 | 1002 | 1003 => self.mouse_reporting = false,
                        1006 => self.mouse_sgr = false,
                        1049 | 1047 | 47 => {
                            if let Some(saved) = self.alt_saved.take() {
                                self.lines = resize_rows(
                                    saved.lines,
                                    self.columns,
                                    self.rows,
                                    &mut self.next_version,
                                );
                                self.cursor = (
                                    saved.cursor.0.min(self.columns - 1),
                                    saved.cursor.1.min(self.rows - 1),
                                );
                                self.style = saved.style;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn sgr(&mut self, parameters: &[usize]) {
        let parameters = if parameters.is_empty() {
            &[0][..]
        } else {
            parameters
        };
        let mut i = 0usize;
        while i < parameters.len() {
            let value = parameters[i];
            match value {
                0 => self.style = Cell::default(),
                1 => self.style.attrs |= ATTR_BOLD,
                2 => self.style.attrs |= ATTR_DIM,
                7 => self.style.attrs |= ATTR_INVERSE,
                22 => self.style.attrs &= !(ATTR_BOLD | ATTR_DIM),
                27 => self.style.attrs &= !ATTR_INVERSE,
                30..=37 => self.style.fg = (value - 30) as u8,
                39 => self.style.fg = DEFAULT_COLOR,
                40..=47 => self.style.bg = (value - 40) as u8,
                49 => self.style.bg = DEFAULT_COLOR,
                90..=97 => self.style.fg = (value - 90 + 8) as u8,
                100..=107 => self.style.bg = (value - 100 + 8) as u8,
                38 | 48 => {
                    let is_fg = value == 38;
                    let mapped = match parameters.get(i + 1).copied() {
                        Some(5) => {
                            if let Some(&idx) = parameters.get(i + 2) {
                                i += 2;
                                Some(xterm_256_to_ansi16(idx as u8))
                            } else {
                                None
                            }
                        }
                        Some(2) => {
                            if let (Some(&r), Some(&g), Some(&b)) = (
                                parameters.get(i + 2),
                                parameters.get(i + 3),
                                parameters.get(i + 4),
                            ) {
                                i += 4;
                                Some(rgb_to_ansi16(r as u8, g as u8, b as u8))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    if let Some(ansi) = mapped {
                        if is_fg {
                            self.style.fg = ansi;
                        } else {
                            self.style.bg = ansi;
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
        // If shrinking height below the cursor on primary screen, push top rows into scrollback.
        if rows < self.rows && self.alt_saved.is_none() && self.cursor.1 >= rows {
            let overflow = (self.cursor.1 + 1 - rows).min(self.lines.len());
            for _ in 0..overflow {
                let removed = self.lines.remove(0);
                let id = self.total_scrolled;
                let line = Arc::new(ScrollLine::from_cells(&removed.cells));
                self.scrollback.push_back(ScrollEntry { id, line });
                if self.scrollback.len() > MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
                self.total_scrolled += 1;
            }
            self.cursor.1 = self.cursor.1.saturating_sub(overflow);
        }
        let old = std::mem::take(&mut self.lines);
        self.lines = resize_rows(old, columns, rows, &mut self.next_version);
        self.columns = columns;
        self.rows = rows;
        self.cursor.0 = self.cursor.0.min(columns - 1);
        self.cursor.1 = self.cursor.1.min(rows - 1);
        self.scroll_from_bottom = self.scroll_from_bottom.min(self.scrollback.len());
    }

    fn line_cells_char(&self, abs_line: u64, out: &mut String) -> bool {
        out.clear();
        let oldest = self.oldest_abs_line();
        if abs_line < self.total_scrolled {
            if abs_line < oldest || self.alt_saved.is_some() {
                return false;
            }
            let idx = (abs_line - oldest) as usize;
            self.scrollback[idx]
                .line
                .push_text_trimmed(self.columns, out);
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
            if abs != end_line {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
            }
        }
        Some(out.trim_end().to_owned())
    }

    pub fn find_matches(&self, query: &str) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let needle = query.to_ascii_lowercase();
        let needle_chars: Vec<char> = needle.chars().collect();
        let mut matches = Vec::new();
        let oldest = self.oldest_abs_line();
        let end_abs = self.total_scrolled + self.rows as u64;
        let mut line_buf = String::with_capacity(self.columns);
        let mut chars: Vec<char> = Vec::with_capacity(self.columns);
        for abs in oldest..end_abs {
            if !self.line_cells_char(abs, &mut line_buf) {
                continue;
            }
            chars.clear();
            chars.extend(line_buf.chars().map(|c| c.to_ascii_lowercase()));
            if chars.len() < needle_chars.len() {
                continue;
            }
            let mut col = 0usize;
            while col + needle_chars.len() <= chars.len() {
                if chars[col..col + needle_chars.len()] == needle_chars[..] {
                    matches.push(SearchMatch {
                        abs_line: abs,
                        start_col: col,
                        end_col: col + needle_chars.len(),
                    });
                    col += needle_chars.len();
                } else {
                    col += 1;
                }
            }
        }
        matches
    }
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
        });
    }
    while out.len() < rows {
        let v = *next_version;
        *next_version = next_version.wrapping_add(1).max(1);
        out.push(ScreenRow::blank(columns, v));
    }
    out
}

fn xterm_256_to_ansi16(idx: u8) -> u8 {
    if idx < 16 {
        return idx;
    }
    if idx >= 232 {
        let level = (idx - 232) * 10 + 8;
        return rgb_to_ansi16(level, level, level);
    }
    let c = idx - 16;
    let r = c / 36;
    let g = (c % 36) / 6;
    let b = c % 6;
    let to_u8 = |v: u8| if v == 0 { 0 } else { v * 40 + 55 };
    rgb_to_ansi16(to_u8(r), to_u8(g), to_u8(b))
}

fn rgb_to_ansi16(r: u8, g: u8, b: u8) -> u8 {
    const REFS: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (190, 60, 60),
        (60, 170, 90),
        (200, 150, 40),
        (50, 110, 220),
        (170, 80, 210),
        (50, 165, 185),
        (205, 210, 220),
        (110, 115, 125),
        (255, 90, 85),
        (80, 220, 130),
        (255, 195, 70),
        (90, 160, 255),
        (215, 145, 255),
        (85, 225, 245),
        (250, 250, 255),
    ];
    let mut best = 0u8;
    let mut best_dist = u32::MAX;
    for (i, &(rr, gg, bb)) in REFS.iter().enumerate() {
        let dr = i32::from(r) - i32::from(rr);
        let dg = i32::from(g) - i32::from(gg);
        let db = i32::from(b) - i32::from(bb);
        let d = (dr * dr + dg * dg + db * db) as u32;
        if d < best_dist {
            best_dist = d;
            best = i as u8;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_stays_compact_and_scrollback_is_bounded_at_ten_thousand_lines() {
        assert_eq!(std::mem::size_of::<Cell>(), 8);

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
        assert_eq!(terminal.screen_cell(0, 0).fg, 1);
        assert_eq!(terminal.screen_cell(0, 1).character, 'n');

        // 256-color and truecolor SGR keep cursor intact and map cleanly.
        terminal.feed(b"\x1b[38;5;196;48;2;0;128;0mX\x1b[0m");
        assert_ne!(terminal.screen_cell(4, 1).fg, DEFAULT_COLOR);
        assert_ne!(terminal.screen_cell(4, 1).bg, DEFAULT_COLOR);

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
}
