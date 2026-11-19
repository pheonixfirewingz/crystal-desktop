//! Onyx terminal emulator: raw Linux PTY, bounded terminal state, and Crystal UI.
use crystal_sys::fd::AsFd;
use crystal_ui::client::{Canvas, Event, GlassKind, GlassRegion, Rect, Theme, Window, rgba};
use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut command = None;
    let mut initial_tabs = 1usize;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--command" => command = Some(args.next().ok_or("--command requires a shell command")?),
            "--tabs" => {
                initial_tabs = args.next().ok_or("--tabs requires 1..8")?.parse()?;
                if !(1..=8).contains(&initial_tabs) {
                    return Err("--tabs requires 1..8".into());
                }
            }
            "--help" | "-h" => {
                println!("crystal-onyx [--command SHELL-COMMAND] [--tabs 1..8]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {argument}").into()),
        }
    }
    let mut window = Window::connect_with_app_id("Onyx Terminal", "crystal.onyx", (500, 332))?;
    let mut sessions = (0..initial_tabs)
        .map(|_| Session::new(90, 52, command.as_deref()))
        .collect::<io::Result<Vec<_>>>()?;
    let mut active = 0usize;
    let mut size = (760, 480);
    let mut modifiers = 0u32;
    let mut pointer = (0.0, 0.0);
    let mut selection: Option<(usize, usize)> = None;
    let mut selecting = false;
    let mut search = String::new();
    let mut searching = false;
    let mut dirty = false;
    let mut configured = false;
    let mut awaiting_frame = false;
    let (mut app_config, _) =
        crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(app_config.path())?;
    let mut running = true;
    while running {
        if config_watcher.changed()? {
            let _ = app_config.reload();
            dirty = true;
        }
        for (index, session) in sessions.iter_mut().enumerate() {
            dirty |= session.pump()? && index == active;
        }
        if let Some(text) = window.take_clipboard_text()? {
            sessions[active].pty.master().write_all(text.as_bytes())?;
        }
        while let Some(event) = window.poll_event()? {
            match event {
                Event::Configure { width, height } => {
                    configured = true;
                    size = (width, height);
                    let columns = (width.saturating_sub(24) / 6).max(1) as usize;
                    let rows = (height.saturating_sub(48) / 8).max(1) as usize;
                    for session in &mut sessions {
                        session.terminal.resize(columns, rows);
                        session.pty.resize(columns as u16, rows as u16)?;
                    }
                    dirty = true;
                }
                Event::Theme(_) => dirty = true,
                Event::Close => running = false,
                Event::Frame => awaiting_frame = false,
                Event::Modifiers { depressed, .. } => modifiers = depressed,
                Event::PointerEnter { x, y, .. } | Event::PointerMotion { x, y, .. } => {
                    pointer = (x, y);
                    if selecting
                        && let Some(index) = terminal_cell_at(&sessions[active].terminal, pointer)
                        && let Some((anchor, _)) = selection
                    {
                        selection = Some((anchor, index));
                        dirty = true;
                    }
                }
                Event::PointerButton {
                    button: 0x110,
                    pressed,
                    ..
                } => {
                    if pressed {
                        if pointer.1 < 30.0 {
                            let tab = ((pointer.0 - 12.0).max(0.0) / 106.0) as usize;
                            if tab < sessions.len() {
                                active = tab;
                                selection = None;
                                searching = false;
                                dirty = true;
                            }
                        } else if let Some(index) =
                            terminal_cell_at(&sessions[active].terminal, pointer)
                        {
                            selection = Some((index, index));
                            selecting = true;
                            dirty = true;
                        }
                    } else {
                        selecting = false;
                    }
                }
                Event::Key { key, pressed: true } => {
                    let control = modifiers & 4 != 0;
                    let shift = modifiers & 1 != 0;
                    if searching {
                        match key {
                            1 | 28 => searching = false,
                            14 => {
                                search.pop();
                            }
                            _ if !control => {
                                if let Some(byte) = key_ascii(key, shift) {
                                    search.push(byte as char);
                                } else if key == 57 {
                                    search.push(' ');
                                }
                            }
                            _ => {}
                        }
                        dirty = true;
                    } else if control && shift && key == 46 {
                        if let Some(text) = sessions[active].terminal.selected_text(selection) {
                            window.set_clipboard_text(&text)?;
                        }
                    } else if control && shift && key == 47 {
                        window.request_clipboard_text()?;
                    } else if control && shift && key == 33 {
                        searching = true;
                        search.clear();
                        dirty = true;
                    } else if control && shift && key == 20 {
                        let columns = sessions[active].terminal.columns;
                        let rows = sessions[active].terminal.rows;
                        sessions.push(Session::new(columns, rows, command.as_deref())?);
                        active = sessions.len() - 1;
                        selection = None;
                        searching = false;
                        dirty = true;
                    } else if control && shift && key == 17 {
                        if sessions.len() == 1 {
                            running = false;
                        } else {
                            sessions.remove(active);
                            active = active.min(sessions.len() - 1);
                            selection = None;
                            searching = false;
                            dirty = true;
                        }
                    } else if control && key == 15 {
                        active = (active + 1) % sessions.len();
                        selection = None;
                        searching = false;
                        dirty = true;
                    } else if key == 1 {
                        running = false;
                    } else if let Some(bytes) = key_bytes(key, modifiers) {
                        sessions[active].pty.master().write_all(&bytes)?;
                    }
                }
                _ => {}
            }
        }
        // Redraw at most once per compositor frame: heavy output coalesces
        // into one frame instead of one buffer per read.
        if dirty && configured && !awaiting_frame {
            awaiting_frame = true;
            render(
                &mut window,
                &sessions[active].terminal,
                size.0,
                size.1,
                ViewState {
                    selection,
                    search: searching.then_some(search.as_str()),
                    active_tab: active,
                    tab_count: sessions.len(),
                },
            )?;
            dirty = false;
        }
        if !running {
            break;
        }
        let mut fds = sessions
            .iter()
            .filter(|session| session.alive)
            .map(|session| session.pty.master().as_fd())
            .collect::<Vec<_>>();
        fds.push(config_watcher.as_fd());
        window.wait(&fds, None)?;
    }
    Ok(())
}

struct Session {
    pty: Pty,
    terminal: Terminal,
    /// The child still holds the PTY open; a hung-up master is no longer
    /// polled (it would report readiness forever) but its output stays
    /// visible.
    alive: bool,
}

impl Session {
    fn new(columns: usize, rows: usize, command: Option<&str>) -> io::Result<Self> {
        Ok(Self {
            pty: Pty::spawn(columns as u16, rows as u16, command)?,
            terminal: Terminal::new(columns, rows),
            alive: true,
        })
    }

    /// Feeds everything the PTY has buffered; returns whether output arrived.
    fn pump(&mut self) -> io::Result<bool> {
        let mut bytes = [0u8; 8192];
        let mut received = false;
        while self.alive {
            match self.pty.master().read(&mut bytes) {
                Ok(0) => self.alive = false,
                Ok(count) => {
                    self.terminal.feed(&bytes[..count]);
                    received = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                // EIO: every slave descriptor closed because the child exited.
                Err(_) => self.alive = false,
            }
        }
        Ok(received)
    }
}

struct Pty {
    session: crystal_sys::pty::Pty,
}

impl Pty {
    fn spawn(columns: u16, rows: u16, command: Option<&str>) -> io::Result<Self> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let shell = CString::new(shell)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "SHELL contains NUL"))?;
        let command = command
            .map(CString::new)
            .transpose()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "command contains NUL"))?;
        let argv = match command.as_deref() {
            Some(command) => vec![shell.as_c_str(), c"-lc", command],
            None => vec![shell.as_c_str()],
        };
        let environment = [(c"TERM", c"xterm-256color"), (c"COLORTERM", c"truecolor")];
        let mut pty = Self {
            session: crystal_sys::pty::Pty::spawn(&shell, &argv, &environment)?,
        };
        pty.resize(columns, rows)?;
        Ok(pty)
    }

    fn master(&self) -> &File {
        self.session.master()
    }

    fn resize(&mut self, columns: u16, rows: u16) -> io::Result<()> {
        self.session.resize(
            columns,
            rows,
            columns.saturating_mul(6),
            rows.saturating_mul(8),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cell {
    character: char,
    foreground: u8,
    background: u8,
    bold: bool,
    inverse: bool,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            character: ' ',
            foreground: 7,
            background: 0,
            bold: false,
            inverse: false,
        }
    }
}

enum ParseState {
    Ground,
    Escape,
    Csi(Vec<u8>),
}

struct Terminal {
    columns: usize,
    rows: usize,
    cells: Vec<Cell>,
    cursor: (usize, usize),
    style: Cell,
    state: ParseState,
    scrollback: VecDeque<Vec<Cell>>,
    utf8: Vec<u8>,
}

impl Terminal {
    fn new(columns: usize, rows: usize) -> Self {
        Self {
            columns,
            rows,
            cells: vec![Cell::default(); columns * rows],
            cursor: (0, 0),
            style: Cell::default(),
            state: ParseState::Ground,
            scrollback: VecDeque::new(),
            utf8: Vec::with_capacity(4),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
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
                    self.state = if byte == b'[' {
                        ParseState::Csi(Vec::new())
                    } else {
                        ParseState::Ground
                    };
                }
                ParseState::Csi(sequence) if (0x40..=0x7e).contains(&byte) => {
                    let parameters = std::mem::take(sequence);
                    self.state = ParseState::Ground;
                    self.csi(&parameters, byte);
                }
                ParseState::Csi(sequence) if sequence.len() < 64 => sequence.push(byte),
                ParseState::Csi(_) => self.state = ParseState::Ground,
            }
        }
    }

    fn put(&mut self, character: char) {
        if self.cursor.0 >= self.columns {
            self.cursor.0 = 0;
            self.newline();
        }
        let index = self.cursor.1 * self.columns + self.cursor.0;
        self.cells[index] = Cell {
            character,
            ..self.style
        };
        self.cursor.0 += 1;
    }

    fn newline(&mut self) {
        if self.cursor.1 + 1 < self.rows {
            self.cursor.1 += 1;
        } else {
            self.scrollback
                .push_back(self.cells[..self.columns].to_vec());
            if self.scrollback.len() > 2000 {
                self.scrollback.pop_front();
            }
            self.cells.copy_within(self.columns.., 0);
            self.cells[(self.rows - 1) * self.columns..].fill(Cell::default());
        }
    }

    fn csi(&mut self, bytes: &[u8], final_byte: u8) {
        let text = std::str::from_utf8(bytes).unwrap_or("");
        let private = text.starts_with('?');
        let parameters = text
            .trim_start_matches('?')
            .split(';')
            .map(|value| value.parse::<usize>().unwrap_or(0))
            .collect::<Vec<_>>();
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
            b'H' | b'f' => {
                self.cursor.1 = parameter(0, 1).saturating_sub(1).min(self.rows - 1);
                self.cursor.0 = parameter(1, 1).saturating_sub(1).min(self.columns - 1);
            }
            b'J' if parameter(0, 0) == 2 => {
                self.cells.fill(Cell::default());
                self.cursor = (0, 0);
            }
            b'K' => {
                let start = self.cursor.1 * self.columns + self.cursor.0;
                let end = (self.cursor.1 + 1) * self.columns;
                self.cells[start..end].fill(Cell::default());
            }
            b'm' => self.sgr(&parameters),
            b'h' | b'l' if private && parameters.contains(&1049) => {
                self.cells.fill(Cell::default());
                self.cursor = (0, 0);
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
        for &value in parameters {
            match value {
                0 => self.style = Cell::default(),
                1 => self.style.bold = true,
                7 => self.style.inverse = true,
                22 => self.style.bold = false,
                27 => self.style.inverse = false,
                30..=37 => self.style.foreground = (value - 30) as u8,
                40..=47 => self.style.background = (value - 40) as u8,
                90..=97 => self.style.foreground = (value - 90 + 8) as u8,
                100..=107 => self.style.background = (value - 100 + 8) as u8,
                39 => self.style.foreground = 7,
                49 => self.style.background = 0,
                _ => {}
            }
        }
    }

    fn resize(&mut self, columns: usize, rows: usize) {
        if (columns, rows) == (self.columns, self.rows) {
            return;
        }
        let mut replacement = vec![Cell::default(); columns * rows];
        let copy_rows = rows.min(self.rows);
        let copy_columns = columns.min(self.columns);
        for row in 0..copy_rows {
            replacement[row * columns..row * columns + copy_columns].copy_from_slice(
                &self.cells[row * self.columns..row * self.columns + copy_columns],
            );
        }
        self.columns = columns;
        self.rows = rows;
        self.cells = replacement;
        self.cursor.0 = self.cursor.0.min(columns - 1);
        self.cursor.1 = self.cursor.1.min(rows - 1);
    }

    fn selected_text(&self, selection: Option<(usize, usize)>) -> Option<String> {
        let (first, last) = selection?;
        let start = first.min(last).min(self.cells.len().saturating_sub(1));
        let end = first.max(last).min(self.cells.len().saturating_sub(1));
        let mut text = String::new();
        for index in start..=end {
            text.push(self.cells[index].character);
            if index != end && (index + 1) % self.columns == 0 {
                while text.ends_with(' ') {
                    text.pop();
                }
                text.push('\n');
            }
        }
        Some(text.trim_end().to_owned())
    }
}

fn terminal_cell_at(terminal: &Terminal, pointer: (f64, f64)) -> Option<usize> {
    let x = pointer.0 as i32 - 12;
    let y = pointer.1 as i32 - 38;
    if x < 0 || y < 0 {
        return None;
    }
    let column = x as usize / 6;
    let row = y as usize / 8;
    (column < terminal.columns && row < terminal.rows).then_some(row * terminal.columns + column)
}

struct ViewState<'a> {
    selection: Option<(usize, usize)>,
    search: Option<&'a str>,
    active_tab: usize,
    tab_count: usize,
}

fn render(
    window: &mut Window,
    terminal: &Terminal,
    width: u32,
    height: u32,
    view: ViewState<'_>,
) -> io::Result<()> {
    let tokens = window.tokens();
    let palette = [
        tokens.window_onyx,
        0xffe06c75,
        0xff98c379,
        0xffe5c07b,
        0xff61afef,
        0xffc678dd,
        0xff56b6c2,
        tokens.text,
        0xff5c6370,
        0xffff7a85,
        0xffb5e890,
        0xffffd68a,
        0xff7dc4ff,
        0xffe49bff,
        0xff72d5df,
        tokens.text,
    ];
    let mut canvas = Canvas::new(width, height, tokens.window_onyx);
    canvas.blend_rect(0, 0, width, 30, tokens.window_glass);
    canvas.blend_rect(0, 29, width, 1, tokens.edge);
    for tab in 0..view.tab_count {
        let x = 12 + tab as i32 * 106;
        canvas.blend_rect(
            x,
            6,
            98,
            24,
            if tab == view.active_tab {
                tokens.window_panel
            } else {
                tokens.hover
            },
        );
        if tab == view.active_tab {
            canvas.fill_rect(x, 28, 98, 2, tokens.accent);
        }
        canvas.text(
            x + 12,
            13,
            &format!("SHELL {}", tab + 1),
            if tab == view.active_tab {
                tokens.text
            } else {
                tokens.text_2
            },
            1,
        );
    }
    let selection = view
        .selection
        .map(|(first, last)| (first.min(last), first.max(last)));
    let active_search = view.search;
    let search = view.search.unwrap_or("").to_ascii_lowercase();
    for row in 0..terminal.rows {
        let row_text = terminal.cells[row * terminal.columns..(row + 1) * terminal.columns]
            .iter()
            .map(|cell| cell.character)
            .collect::<String>()
            .to_ascii_lowercase();
        let matches = if search.is_empty() {
            Vec::new()
        } else {
            row_text
                .match_indices(&search)
                .map(|(start, _)| start..start + search.len())
                .collect()
        };
        for column in 0..terminal.columns {
            let cell = terminal.cells[row * terminal.columns + column];
            let (foreground, background) = if cell.inverse {
                (cell.background, cell.foreground)
            } else {
                (cell.foreground, cell.background)
            };
            let x = 12 + column as i32 * 6;
            let y = 38 + row as i32 * 8;
            let index = row * terminal.columns + column;
            let selected = selection.is_some_and(|(start, end)| (start..=end).contains(&index));
            let search_match = matches.iter().any(|range| range.contains(&column));
            if selected || search_match {
                canvas.blend_rect(
                    x,
                    y,
                    6,
                    8,
                    if selected {
                        rgba(tokens.accent & 0xff_ffff, 96)
                    } else {
                        rgba(tokens.warn & 0xff_ffff, 96)
                    },
                );
            } else if background != 0 {
                canvas.fill_rect(x, y, 6, 8, palette[background as usize]);
            }
            if cell.character != ' ' {
                let color = palette[foreground as usize];
                canvas.text(x, y, &cell.character.to_string(), color, 1);
                if cell.bold {
                    canvas.text(x + 1, y, &cell.character.to_string(), color, 1);
                }
            }
        }
    }
    let cursor_x = 12 + terminal.cursor.0 as i32 * 6;
    let cursor_y = 38 + terminal.cursor.1 as i32 * 8;
    canvas.fill_rect(cursor_x, cursor_y + 7, 5, 1, tokens.accent);
    if let Some(query) = active_search {
        let find_y = height.saturating_sub(30) as i32;
        canvas.blend_rect(0, find_y, width, 30, tokens.window_glass);
        canvas.blend_rect(0, find_y, width, 1, tokens.edge);
        canvas.text(
            12,
            height.saturating_sub(20) as i32,
            "FIND:",
            tokens.accent,
            1,
        );
        canvas.text(54, height.saturating_sub(20) as i32, query, tokens.text, 1);
    }
    window.set_glass_regions(&[GlassRegion {
        rect: Rect {
            x: 0,
            y: 0,
            width,
            height,
        },
        radius: Theme::WINDOW_RADIUS,
        kind: GlassKind::Onyx,
    }])?;
    window.draw_argb(width, height, canvas.pixels())
}

fn key_bytes(key: u32, modifiers: u32) -> Option<Vec<u8>> {
    let shifted = modifiers & 1 != 0;
    let control = modifiers & 4 != 0;
    let mut value = match key {
        1 => return Some(vec![0x1b]),
        14 => return Some(vec![0x7f]),
        15 => return Some(vec![b'\t']),
        28 => return Some(vec![b'\r']),
        57 => b' ',
        103 => return Some(b"\x1b[A".to_vec()),
        108 => return Some(b"\x1b[B".to_vec()),
        105 => return Some(b"\x1b[D".to_vec()),
        106 => return Some(b"\x1b[C".to_vec()),
        _ => key_ascii(key, shifted)?,
    };
    if control && value.is_ascii_alphabetic() {
        value = value.to_ascii_uppercase() & 0x1f;
    }
    Some(vec![value])
}

fn key_ascii(key: u32, shifted: bool) -> Option<u8> {
    let normal = match key {
        2..=10 => b"123456789"[(key - 2) as usize],
        11 => b'0',
        16..=25 => b"qwertyuiop"[(key - 16) as usize],
        30..=38 => b"asdfghjkl"[(key - 30) as usize],
        44..=50 => b"zxcvbnm"[(key - 44) as usize],
        12 => b'-',
        13 => b'=',
        26 => b'[',
        27 => b']',
        39 => b';',
        40 => b'\'',
        43 => b'\\',
        51 => b',',
        52 => b'.',
        53 => b'/',
        _ => return None,
    };
    if shifted {
        Some(match normal {
            b'a'..=b'z' => normal.to_ascii_uppercase(),
            b'1' => b'!',
            b'2' => b'@',
            b'3' => b'#',
            b'4' => b'$',
            b'5' => b'%',
            b'6' => b'^',
            b'7' => b'&',
            b'8' => b'*',
            b'9' => b'(',
            b'0' => b')',
            b'-' => b'_',
            b'=' => b'+',
            b'[' => b'{',
            b']' => b'}',
            b';' => b':',
            b'\'' => b'"',
            b'\\' => b'|',
            b',' => b'<',
            b'.' => b'>',
            b'/' => b'?',
            _ => normal,
        })
    } else {
        Some(normal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parses_cursor_color_clear_and_scrollback() {
        let mut terminal = Terminal::new(5, 2);
        terminal.feed(b"one\n\r\x1b[31mred\x1b[0m\n\rnext");
        assert_eq!(terminal.scrollback.len(), 1);
        assert_eq!(terminal.cells[0].character, 'r');
        assert_eq!(terminal.cells[0].foreground, 1);
        assert_eq!(terminal.cells[5].character, 'n');
        terminal.feed(b"\x1b[2J");
        assert!(terminal.cells.iter().all(|cell| *cell == Cell::default()));
    }

    #[test]
    fn maps_physical_keys_with_shift_and_control() {
        assert_eq!(key_bytes(30, 0), Some(vec![b'a']));
        assert_eq!(key_bytes(30, 1), Some(vec![b'A']));
        assert_eq!(key_bytes(46, 4), Some(vec![3]));
        assert_eq!(key_bytes(103, 0), Some(b"\x1b[A".to_vec()));
    }

    #[test]
    fn extracts_multiline_pointer_selection() {
        let mut terminal = Terminal::new(5, 2);
        terminal.feed(b"hello\r\nworld");
        assert_eq!(
            terminal.selected_text(Some((0, 9))).as_deref(),
            Some("hello\nworld")
        );
        assert_eq!(terminal_cell_at(&terminal, (12.0, 38.0)), Some(0));
        assert_eq!(terminal_cell_at(&terminal, (42.0, 38.0)), None);
    }

    #[test]
    fn pty_runs_the_configured_shell_and_carries_output() {
        let pty = Pty::spawn(80, 24, None).unwrap();
        pty.master()
            .write_all(b"printf 'ONYX_PTY_OK\\n'; exit\n")
            .unwrap();
        let started = std::time::Instant::now();
        let mut output = Vec::new();
        let mut buffer = [0u8; 1024];
        while started.elapsed() < Duration::from_secs(2) {
            match pty.master().read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    output.extend_from_slice(&buffer[..count]);
                    if output.windows(11).any(|window| window == b"ONYX_PTY_OK") {
                        return;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("PTY read failed: {error}"),
            }
        }
        panic!("shell output missing: {}", String::from_utf8_lossy(&output));
    }
}
