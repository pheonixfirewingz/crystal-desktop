//! Onyx terminal emulator on `crystal-ui`: adaptive terminal glass, Geist Mono
//! grid with per-row damage, floating pill tabs, auto-hiding overlay
//! scrollbar, 10,000-line bounded scrollback, selection, find, and PTY I/O.

mod grid;
mod pty;
mod terminal;

use crystal_config::{ConfigStore, ConfigWatcher};
use crystal_sys::fd::AsFd;
use crystal_ui::anim::MotionPolicy;
#[cfg(test)]
use crystal_ui::event::PointerButton;
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point, Radii, Scale, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, PanelBox, PressStyle, Row, Stack};
use crystal_ui::text::{TextEngine, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Divider, Icon, Label, Scrollbar, TabItem, Tabs, menu, menu_item, menu_separator,
};
use crystal_ui::{
    App, Breakpoint, Redraw, Source, SourceSet, SurfaceId, SurfaceRoleSpec, SurfaceSpec, UpdateCx,
    ViewCx,
};
use grid::{GRID_PADDING, TERM_FONT_SIZE, TERM_LINE_HEIGHT_MULT, TerminalGrid, hit_test_cell};
use pty::{Session, key_bytes_for_mode};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use terminal::SearchMatch;

/// Longest an application may hold a synchronized update (`?2026h`)
/// before the screen is drawn anyway.
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);

const CONTEXT_MENU_SURFACE: SurfaceId = SurfaceId(2);
const SOURCE_CONFIG: u32 = 0;

const FIND_BAR_HEIGHT: f32 = 36.0;
const MENU_WIDTH: f32 = 240.0;
const MENU_HEIGHT: f32 = 190.0;
const SHADOW_SIDE: i32 = 24;
const SHADOW_TOP: i32 = 12;
const SHADOW_BOTTOM: i32 = 36;

/// Linux evdev keycodes for `Ctrl+Shift+<key>` shortcuts.
const KEY_W: u32 = 17;
const KEY_T: u32 = 20;
const KEY_F: u32 = 33;
const KEY_C: u32 = 46;
const KEY_V: u32 = 47;

#[derive(Clone, Copy)]
enum ScrollDirection {
    Up,
    Down,
}

#[derive(Clone, Copy)]
enum SearchDirection {
    Next,
    Previous,
}

#[derive(Clone, Debug, PartialEq)]
enum Msg {
    SelectTab(usize),
    CloseTab(usize),
    HoverTab(Option<usize>),
    NewTab,
    ScrollUp(Point),
    ScrollDown(Point),
    ScrollTo(f32),
    PointerDown(Point),
    PointerDrag(Point),
    PointerUp(Point),
    MiddleClick(Point),
    OpenMenu(Point),
    MenuCopy,
    MenuPaste,
    MenuFind,
    FindPrev,
    FindNext,
    FindClose,
}

/// A spawned hyperlink opener watched on Onyx's single poll set until it exits.
struct Opener {
    id: u32,
    child: std::process::Child,
    exit_fd: crystal_sys::fd::OwnedFd,
}

/// Validates an OSC 8 hyperlink URI before passing it to the opener.
fn is_safe_hyperlink(uri: &str) -> bool {
    if uri.is_empty() || uri.chars().any(char::is_control) {
        return false;
    }
    let lower = uri.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://")
}

/// Paste text as a terminal sends it: newlines become CR, and in bracketed
/// mode the text is wrapped with every ESC removed so it cannot end the
/// bracket early.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed {
        return normalized.into_bytes();
    }
    let mut out = Vec::with_capacity(normalized.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend(normalized.bytes().filter(|&b| b != 0x1b));
    out.extend_from_slice(b"\x1b[201~");
    out
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    let mut args = std::env::args().skip(1);
    let mut command = None;
    let mut initial_tabs = 1usize;
    let mut no_animations = false;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--command" => command = Some(args.next().ok_or("--command requires a shell command")?),
            "--tabs" => {
                initial_tabs = args.next().ok_or("--tabs requires 1..8")?.parse()?;
                if !(1..=8).contains(&initial_tabs) {
                    return Err("--tabs requires 1..8".into());
                }
            }
            "--no-animations" => no_animations = true,
            "--help" | "-h" => {
                println!("crystal-onyx [--command SHELL-COMMAND] [--tabs 1..8] [--no-animations]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {argument}").into()),
        }
    }

    let app = OnyxApp::new(command, initial_tabs, no_animations)?;
    crystal_ui::run(
        SurfaceSpec::toplevel("Onyx", "crystal.onyx", (760, 470)),
        app,
    )?;
    Ok(())
}

struct OnyxApp {
    command: Option<String>,
    no_animations: bool,
    sessions: Vec<Session>,
    next_session_id: u32,
    active: usize,
    hovered_tab: Option<usize>,
    viewport: Size,
    scale: Scale,
    cell_size: Size,
    selection: Option<((u64, usize), (u64, usize))>,
    selecting: bool,
    /// The primary button went down while the application had the mouse.
    mouse_button_down: bool,
    /// Last cell reported to the application; wheel events reuse it.
    last_mouse_cell: Option<(usize, usize)>,
    /// Redraw deadline while the active tab holds a synchronized update.
    sync_deadline: Option<Instant>,
    searching: bool,
    search: String,
    search_matches: Vec<SearchMatch>,
    search_match_idx: usize,
    scroll_activity: u64,
    menu_open: bool,
    drag_over: bool,
    config: Option<ConfigStore>,
    config_watcher: Option<ConfigWatcher>,
    openers: Vec<Opener>,
    unwatched_openers: Vec<std::process::Child>,
}

impl OnyxApp {
    fn new(
        command: Option<String>,
        initial_tabs: usize,
        no_animations: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut next_session_id = 1u32;
        let mut sessions = Vec::with_capacity(initial_tabs);
        for _ in 0..initial_tabs {
            let id = next_session_id;
            next_session_id += 1;
            sessions.push(Session::new(
                id,
                90,
                24,
                720,
                456,
                command.as_deref(),
                None,
            )?);
        }
        let (config, config_watcher) = match crystal_config::config_path() {
            Ok(path) => match ConfigStore::open_resilient(path) {
                Ok((store, _)) => {
                    let watcher = ConfigWatcher::new(store.path()).ok();
                    (Some(store), watcher)
                }
                Err(_) => (None, None),
            },
            Err(_) => (None, None),
        };
        Ok(Self {
            command,
            no_animations,
            sessions,
            next_session_id,
            active: 0,
            hovered_tab: None,
            viewport: Size::new(760.0, 470.0),
            scale: Scale::ONE,
            cell_size: Size::new(7.5, 19.0),
            selection: None,
            selecting: false,
            mouse_button_down: false,
            last_mouse_cell: None,
            sync_deadline: None,
            searching: false,
            search: String::new(),
            search_matches: Vec::new(),
            search_match_idx: 0,
            scroll_activity: 0,
            menu_open: false,
            drag_over: false,
            config,
            config_watcher,
            openers: Vec::new(),
            unwatched_openers: Vec::new(),
        })
    }

    fn sync_config(&self, cx: &mut UpdateCx) {
        if let Some(store) = &self.config {
            let cfg = store.current();
            cx.set_motion_policy(MotionPolicy {
                animations: !self.no_animations && cfg.animations,
                reduce_motion: false,
                power_saver: cfg.quick.power_saver,
            });
            cx.apply_accessibility(cfg);
        } else if self.no_animations {
            cx.set_motion_policy(MotionPolicy {
                animations: false,
                ..MotionPolicy::default()
            });
        }
    }

    fn grid_dimensions(&self) -> (usize, usize) {
        let bp = Breakpoint::from_logical_width(self.viewport.width);
        let tab_h = if self.sessions.len() > 1 {
            Tabs::<Msg>::bar_height(bp)
        } else {
            0.0
        };
        let find_h = if self.searching { FIND_BAR_HEIGHT } else { 0.0 };
        let avail_w = (self.viewport.width - GRID_PADDING.horizontal()).max(self.cell_size.width);
        let avail_h = (self.viewport.height - tab_h - find_h - GRID_PADDING.vertical())
            .max(self.cell_size.height);
        let cols = (avail_w / self.cell_size.width.max(1.0)).floor().max(1.0) as usize;
        let rows = (avail_h / self.cell_size.height.max(1.0)).floor().max(1.0) as usize;
        (cols, rows)
    }

    fn phys_grid_size(&self, cols: usize, rows: usize) -> (u16, u16) {
        let phys_w = self
            .scale
            .to_physical_u32(cols as f32 * self.cell_size.width)
            .min(u32::from(u16::MAX)) as u16;
        let phys_h = self
            .scale
            .to_physical_u32(rows as f32 * self.cell_size.height)
            .min(u32::from(u16::MAX)) as u16;
        (phys_w, phys_h)
    }

    fn sync_terminal_size(&mut self) {
        let (cols, rows) = self.grid_dimensions();
        let (phys_w, phys_h) = self.phys_grid_size(cols, rows);
        let cols_u16 = u16::try_from(cols).unwrap_or(u16::MAX);
        let rows_u16 = u16::try_from(rows).unwrap_or(u16::MAX);
        for session in &mut self.sessions {
            session.terminal.resize(cols, rows);
            if let Some(pty) = session.pty.as_mut() {
                let _ = pty.resize(cols_u16, rows_u16, phys_w, phys_h);
            }
        }
        if self.searching {
            self.refresh_search(false);
        }
    }

    fn alloc_source_id(&mut self) -> u32 {
        let id = self.next_session_id;
        self.next_session_id = self.next_session_id.wrapping_add(1).max(1);
        id
    }

    fn open_hyperlink(&mut self, uri: &str) {
        self.unwatched_openers
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        if !is_safe_hyperlink(uri) {
            return;
        }
        let opener = std::env::var("CRYSTAL_FILE_OPENER").unwrap_or_else(|_| "xdg-open".into());
        let mut cmd = std::process::Command::new(opener);
        cmd.arg(uri)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let Ok(child) = crystal_sys::process::spawn(&mut cmd) else {
            return;
        };
        if let Ok(exit_fd) = crystal_sys::process::exit_notifier(&child) {
            let id = self.alloc_source_id();
            self.openers.push(Opener { id, child, exit_fd });
            return;
        }
        // Fallback when exit_notifier is unavailable: reap on a helper thread,
        // or retain the Child for non-blocking reaping if thread creation fails.
        let slot = Arc::new(Mutex::new(Some(child)));
        let thread_slot = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("onyx-opener-reaper".into())
            .spawn(move || {
                let child = thread_slot.lock().ok().and_then(|mut guard| guard.take());
                if let Some(mut child) = child {
                    let _ = child.wait();
                }
            });
        if spawned.is_err()
            && let Some(child) = slot.lock().ok().and_then(|mut guard| guard.take())
        {
            self.unwatched_openers.push(child);
        }
    }

    fn add_tab(&mut self) -> Redraw {
        let (cols, rows) = self.grid_dimensions();
        let (phys_w, phys_h) = self.phys_grid_size(cols, rows);
        let id = self.alloc_source_id();
        let cwd = self
            .sessions
            .get(self.active)
            .and_then(|s| s.terminal.cwd.clone());
        let Ok(session) = Session::new(
            id,
            cols,
            rows,
            phys_w,
            phys_h,
            self.command.as_deref(),
            cwd.as_deref(),
        ) else {
            return Redraw::None;
        };
        let was_single = self.sessions.len() == 1;
        self.sessions.push(session);
        self.active = self.sessions.len() - 1;
        self.hovered_tab = None;
        self.selection = None;
        self.selecting = false;
        self.searching = false;
        self.search.clear();
        self.search_matches.clear();
        if was_single {
            self.sync_terminal_size();
        }
        Redraw::View
    }

    fn close_tab(&mut self, index: usize, cx: &mut UpdateCx) -> Redraw {
        if index >= self.sessions.len() {
            return Redraw::None;
        }
        if self.sessions.len() == 1 {
            self.close_menu(cx);
            cx.quit();
            return Redraw::None;
        }
        let was_two = self.sessions.len() == 2;
        self.sessions.remove(index);
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len() - 1;
        } else if index < self.active {
            self.active -= 1;
        }
        self.hovered_tab = None;
        self.selection = None;
        self.selecting = false;
        if was_two {
            self.sync_terminal_size();
        } else if self.searching {
            self.refresh_search(false);
        }
        Redraw::View
    }

    fn select_tab(&mut self, index: usize) -> Redraw {
        if index >= self.sessions.len() || index == self.active {
            return Redraw::None;
        }
        self.active = index;
        self.selection = None;
        self.selecting = false;
        if self.searching {
            self.refresh_search(false);
        }
        Redraw::View
    }

    fn close_menu(&mut self, cx: &mut UpdateCx) {
        if self.menu_open {
            self.menu_open = false;
            cx.close_surface(CONTEXT_MENU_SURFACE);
        }
    }

    fn tab_bar_offset(&self) -> f32 {
        if self.sessions.len() > 1 {
            Tabs::<Msg>::bar_height(Breakpoint::from_logical_width(self.viewport.width))
        } else {
            0.0
        }
    }

    fn open_menu(&mut self, pos: Point, cx: &mut UpdateCx) {
        self.close_menu(cx);
        self.selecting = false;
        let tab_offset = self.tab_bar_offset();
        let max_x = (self.viewport.width - MENU_WIDTH - 8.0).max(8.0);
        let max_y = (self.viewport.height - MENU_HEIGHT - 8.0).max(8.0);
        let menu_x = pos.x.clamp(8.0, max_x).round() as i32;
        let menu_y = (pos.y + tab_offset).clamp(8.0, max_y).round() as i32;
        let surf_w = MENU_WIDTH as u32 + SHADOW_SIDE as u32 * 2;
        let surf_h = MENU_HEIGHT as u32 + SHADOW_TOP as u32 + SHADOW_BOTTOM as u32;
        cx.open_surface(
            CONTEXT_MENU_SURFACE,
            SurfaceSpec {
                role: SurfaceRoleSpec::Popup {
                    parent: SurfaceId::PRIMARY,
                    anchor_x: menu_x - SHADOW_SIDE - 1,
                    anchor_y: menu_y - SHADOW_TOP - 1,
                    anchor_w: 1,
                    anchor_h: 1,
                    width: surf_w,
                    height: surf_h,
                },
                initial_size: (surf_w, surf_h),
                min_size: None,
                argb: true,
            },
        );
        self.menu_open = true;
    }

    fn refresh_search(&mut self, jump_to_last: bool) {
        self.search_matches = self.sessions[self.active]
            .terminal
            .find_matches(&self.search);
        if self.search_matches.is_empty() {
            self.search_match_idx = 0;
            return;
        }
        if jump_to_last {
            self.search_match_idx = self.search_matches.len() - 1;
        } else {
            self.search_match_idx = self.search_match_idx.min(self.search_matches.len() - 1);
        }
        let target = self.search_matches[self.search_match_idx].abs_line;
        if self.sessions[self.active]
            .terminal
            .scroll_to_abs_line(target)
        {
            self.scroll_activity = self.scroll_activity.wrapping_add(1);
        }
    }

    fn open_find(&mut self) {
        let was_searching = self.searching;
        self.searching = true;
        self.search.clear();
        self.search_matches.clear();
        self.search_match_idx = 0;
        if !was_searching {
            self.sync_terminal_size();
        }
    }

    fn close_find(&mut self) {
        self.searching = false;
        self.search.clear();
        self.search_matches.clear();
        self.sync_terminal_size();
    }

    fn step_search(&mut self, direction: SearchDirection) {
        if self.search_matches.is_empty() {
            return;
        }
        match direction {
            SearchDirection::Next => {
                self.search_match_idx = (self.search_match_idx + 1) % self.search_matches.len();
            }
            SearchDirection::Previous => {
                if self.search_match_idx == 0 {
                    self.search_match_idx = self.search_matches.len() - 1;
                } else {
                    self.search_match_idx -= 1;
                }
            }
        }
        let target = self.search_matches[self.search_match_idx].abs_line;
        if self.sessions[self.active]
            .terminal
            .scroll_to_abs_line(target)
        {
            self.scroll_activity = self.scroll_activity.wrapping_add(1);
        }
    }

    fn handle_scroll(
        &mut self,
        local: Point,
        direction: ScrollDirection,
        cx: &mut UpdateCx,
    ) -> Redraw {
        self.close_menu(cx);
        let shift = cx.modifiers().shift;
        let session = &mut self.sessions[self.active];
        let (col, row) = hit_test_cell(
            local,
            self.cell_size,
            session.terminal.columns,
            session.terminal.rows,
        )
        .or(self.last_mouse_cell)
        .unwrap_or((0, 0));
        let (button, app_key, normal_key) = match direction {
            ScrollDirection::Up => (64, b"\x1bOA".as_slice(), b"\x1b[A".as_slice()),
            ScrollDirection::Down => (65, b"\x1bOB".as_slice(), b"\x1b[B".as_slice()),
        };
        if !shift && let Some(bytes) = session.terminal.encode_mouse(button, col, row, true) {
            self.last_mouse_cell = Some((col, row));
            if let Some(pty) = session.pty.as_ref() {
                let _ = pty.master().write_all(&bytes);
            }
            Redraw::None
        } else if !shift && session.terminal.on_alt_screen() {
            let bytes = if session.terminal.application_cursor_keys {
                app_key
            } else {
                normal_key
            };
            if let Some(pty) = session.pty.as_ref() {
                let _ = pty.master().write_all(bytes);
            }
            Redraw::None
        } else {
            let scrolled = match direction {
                ScrollDirection::Up => session.terminal.scroll_up(3),
                ScrollDirection::Down => session.terminal.scroll_down(3),
            };
            if scrolled {
                self.scroll_activity = self.scroll_activity.wrapping_add(1);
                Redraw::View
            } else {
                Redraw::None
            }
        }
    }

    fn view_find_bar(&self) -> Node<Msg> {
        let count_text = if self.search.is_empty() {
            String::new()
        } else if self.search_matches.is_empty() {
            "0/0".to_owned()
        } else {
            format!(
                "{}/{}",
                self.search_match_idx + 1,
                self.search_matches.len()
            )
        };
        let (query_str, query_color) = if self.search.is_empty() {
            ("Find in terminal…", ColorToken::Text3)
        } else {
            (self.search.as_str(), ColorToken::Text)
        };
        let mut items = vec![
            Node::icon(
                Icon::new(IconName::MagnifyingGlass)
                    .with_size(13.0)
                    .with_box_size(16.0)
                    .with_color(ColorToken::Accent),
            ),
            Node::label(
                Label::new(query_str)
                    .with_style(TextStyle::mono(12.5).with_ellipsis(true))
                    .with_color(query_color),
            )
            .grow(1.0),
        ];
        if !count_text.is_empty() {
            items.push(Node::label(
                Label::new(count_text)
                    .with_style(TextStyle::caption().with_tabular(true))
                    .secondary(),
            ));
        }
        items.push(
            Node::panel_box(
                PanelBox::new(Node::icon(
                    Icon::new(IconName::ChevronLeft)
                        .with_size(11.0)
                        .with_box_size(24.0)
                        .with_color(ColorToken::Text2),
                ))
                .pressable(PressStyle::Hover)
                .with_radii(Radii::uniform(6.0)),
            )
            .width_px(24.0)
            .height_px(24.0)
            .key("find_prev")
            .on_click(Msg::FindPrev),
        );
        items.push(
            Node::panel_box(
                PanelBox::new(Node::icon(
                    Icon::new(IconName::ChevronRight)
                        .with_size(11.0)
                        .with_box_size(24.0)
                        .with_color(ColorToken::Text2),
                ))
                .pressable(PressStyle::Hover)
                .with_radii(Radii::uniform(6.0)),
            )
            .width_px(24.0)
            .height_px(24.0)
            .key("find_next")
            .on_click(Msg::FindNext),
        );
        items.push(
            Node::panel_box(
                PanelBox::new(Node::icon(
                    Icon::new(IconName::Xmark)
                        .with_size(11.0)
                        .with_box_size(24.0)
                        .with_color(ColorToken::Text2),
                ))
                .pressable(PressStyle::Hover)
                .with_radii(Radii::uniform(6.0)),
            )
            .width_px(24.0)
            .height_px(24.0)
            .key("find_close")
            .on_click(Msg::FindClose),
        );
        Node::column(Column::new(vec![
            Node::divider(Divider::horizontal()),
            Node::panel_box(
                PanelBox::new(Node::row(
                    Row::new(items).with_gap(8.0).with_align(Align::Center),
                ))
                .with_background(ColorToken::Hover)
                .with_padding(Insets::xy(10.0, 0.0)),
            )
            .height_px(FIND_BAR_HEIGHT - 1.0)
            .fill_width(),
        ]))
        .height_px(FIND_BAR_HEIGHT)
        .fill_width()
        .key("find_bar")
    }

    fn view_context_menu(&self) -> Node<Msg> {
        let rows = vec![
            menu_item(
                Some(IconName::Plus),
                "New tab",
                Some("Ctrl+Shift+T"),
                false,
                Msg::NewTab,
            ),
            menu_separator(),
            menu_item(
                Some(IconName::Copy),
                "Copy",
                Some("Ctrl+Shift+C"),
                false,
                Msg::MenuCopy,
            ),
            menu_item(
                Some(IconName::Paste),
                "Paste",
                Some("Ctrl+Shift+V"),
                false,
                Msg::MenuPaste,
            ),
            menu_item(
                Some(IconName::MagnifyingGlass),
                "Find",
                Some("Ctrl+Shift+F"),
                false,
                Msg::MenuFind,
            ),
            menu_separator(),
            menu_item(
                Some(IconName::Xmark),
                "Close tab",
                Some("Ctrl+Shift+W"),
                false,
                Msg::CloseTab(self.active),
            ),
        ];
        Node::column(
            Column::new(vec![menu(rows, MENU_WIDTH)]).with_padding(Insets::new(
                SHADOW_TOP as f32,
                SHADOW_SIDE as f32,
                SHADOW_BOTTOM as f32,
                SHADOW_SIDE as f32,
            )),
        )
    }
}

impl App for OnyxApp {
    type Msg = Msg;

    /// The terminal takes composed input and the emoji picker at its
    /// cursor; the text goes to the shell as typed.
    fn text_entry(&self, surface: SurfaceId) -> Option<crystal_ui::TextEntry> {
        if surface != SurfaceId::PRIMARY {
            return None;
        }
        let terminal = &self.sessions.get(self.active)?.terminal;
        let (column, row) = terminal.cursor;
        let cell = self.cell_size;
        Some(crystal_ui::TextEntry {
            terminal: true,
            caret: Some(crystal_ui::geom::Rect::new(
                GRID_PADDING.left + column as f32 * cell.width,
                self.tab_bar_offset() + GRID_PADDING.top + row as f32 * cell.height,
                2.0,
                cell.height,
            )),
            ..crystal_ui::TextEntry::default()
        })
    }

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.sync_config(cx);
        let mut any = false;
        for (idx, session) in self.sessions.iter_mut().enumerate() {
            if session.pump() && idx == self.active {
                any = true;
            }
        }
        if any { Redraw::View } else { Redraw::None }
    }

    fn on_configure(
        &mut self,
        surface: SurfaceId,
        viewport: Size,
        scale: Scale,
        text: &TextEngine,
        _cx: &mut UpdateCx,
    ) -> Redraw {
        if surface != SurfaceId::PRIMARY {
            return Redraw::None;
        }
        self.viewport = viewport;
        self.scale = scale;
        self.cell_size = text.mono_cell_size(TERM_FONT_SIZE, TERM_LINE_HEIGHT_MULT, scale);
        self.sync_terminal_size();
        Redraw::View
    }

    fn on_clipboard(&mut self, text: String, _cx: &mut UpdateCx) -> Redraw {
        let terminal = &mut self.sessions[self.active].terminal;
        let scrolled = terminal.scroll_to_bottom();
        let bytes = paste_bytes(&text, terminal.bracketed_paste);
        if let Some(pty) = self.sessions[self.active].pty.as_ref() {
            let _ = pty.master().write_all(&bytes);
        }
        if scrolled {
            self.scroll_activity = self.scroll_activity.wrapping_add(1);
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut set = SourceSet::new();
        if let Some(watcher) = &self.config_watcher {
            set.push(Source::new(SOURCE_CONFIG, watcher.as_fd()));
        }
        for session in &self.sessions {
            if let Some(fd) = session.master_fd() {
                set.push(Source::new(session.id, fd));
            }
        }
        for opener in &self.openers {
            set.push(Source::new(opener.id, opener.exit_fd.as_fd()));
        }
        set
    }

    fn on_source(&mut self, source_id: u32, cx: &mut UpdateCx) -> Redraw {
        if source_id == SOURCE_CONFIG {
            if self
                .config_watcher
                .as_mut()
                .is_some_and(|w| w.changed().unwrap_or(false))
            {
                if let Some(store) = self.config.as_mut() {
                    let _ = store.reload();
                }
                self.sync_config(cx);
                return Redraw::View;
            }
            return Redraw::None;
        }
        if let Some(pos) = self.openers.iter().position(|o| o.id == source_id) {
            let mut opener = self.openers.swap_remove(pos);
            let _ = opener.child.wait();
            return Redraw::None;
        }

        let Some((idx, session)) = self
            .sessions
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.id == source_id)
        else {
            return Redraw::None;
        };
        let received = session.pump();
        let title_changed = session.terminal.title_changed;
        session.terminal.title_changed = false;
        if let Some(text) = session.terminal.clipboard_request.take() {
            cx.set_clipboard(text);
        }
        let synchronized = session.terminal.synchronized;
        let tab_bar_visible = self.sessions.len() > 1;
        if idx == self.active && received && synchronized {
            // Mid-update: draw once the application ends it or the timeout passes.
            self.sync_deadline
                .get_or_insert_with(|| Instant::now() + SYNC_TIMEOUT);
            Redraw::None
        } else if idx == self.active && received {
            self.sync_deadline = None;
            if self.searching && !self.search.is_empty() {
                self.refresh_search(false);
            }
            Redraw::View
        } else if tab_bar_visible && title_changed {
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.sync_deadline
    }

    fn on_deadline(&mut self, now: Instant, _cx: &mut UpdateCx) -> Redraw {
        match self.sync_deadline {
            Some(deadline) if deadline <= now => {
                self.sync_deadline = None;
                Redraw::View
            }
            _ => Redraw::None,
        }
    }

    fn on_keyboard_focus(&mut self, focused: bool, _cx: &mut UpdateCx) -> Redraw {
        let session = &self.sessions[self.active];
        if session.terminal.focus_events
            && let Some(pty) = session.pty.as_ref()
        {
            let report: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            let _ = pty.master().write_all(report);
        }
        Redraw::None
    }

    fn on_key(&mut self, surface: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if key.modifiers.super_key {
            return None;
        }
        if surface == CONTEXT_MENU_SURFACE {
            if key.pressed && key.key == Key::Escape {
                self.close_menu(cx);
                return Some(Redraw::View);
            }
            return None;
        }
        if !key.pressed {
            return Some(Redraw::None);
        }
        if self.menu_open && key.key == Key::Escape {
            self.close_menu(cx);
            return Some(Redraw::View);
        }

        let ctrl = key.modifiers.ctrl;
        let shift = key.modifiers.shift;
        if ctrl && shift && key.code == KEY_T {
            self.close_menu(cx);
            return Some(self.add_tab());
        }
        if ctrl && shift && key.code == KEY_W {
            self.close_menu(cx);
            return Some(self.close_tab(self.active, cx));
        }
        if ctrl && key.key == Key::Tab {
            self.close_menu(cx);
            let next = if shift {
                if self.active == 0 {
                    self.sessions.len() - 1
                } else {
                    self.active - 1
                }
            } else {
                (self.active + 1) % self.sessions.len()
            };
            return Some(self.select_tab(next));
        }
        if ctrl && shift && key.code == KEY_C {
            if let Some(text) = self.sessions[self.active]
                .terminal
                .selected_text(self.selection)
            {
                cx.set_clipboard(text);
            }
            return Some(Redraw::None);
        }
        if ctrl && shift && key.code == KEY_V {
            cx.request_clipboard();
            return Some(Redraw::None);
        }
        if ctrl && shift && key.code == KEY_F {
            self.close_menu(cx);
            self.open_find();
            return Some(Redraw::View);
        }
        if shift && matches!(key.key, Key::PageUp | Key::PageDown | Key::Home | Key::End) {
            let half = (self.sessions[self.active].terminal.rows / 2).max(1);
            let changed = match key.key {
                Key::PageUp => self.sessions[self.active].terminal.scroll_up(half),
                Key::PageDown => self.sessions[self.active].terminal.scroll_down(half),
                Key::Home => self.sessions[self.active].terminal.scroll_to_top(),
                Key::End => self.sessions[self.active].terminal.scroll_to_bottom(),
                _ => false,
            };
            if changed {
                self.scroll_activity = self.scroll_activity.wrapping_add(1);
                return Some(Redraw::View);
            }
            return Some(Redraw::None);
        }

        if self.searching {
            match key.key {
                Key::Escape => {
                    self.close_find();
                    return Some(Redraw::View);
                }
                Key::Enter => {
                    self.step_search(if shift {
                        SearchDirection::Previous
                    } else {
                        SearchDirection::Next
                    });
                    return Some(Redraw::View);
                }
                Key::Backspace => {
                    self.search.pop();
                    self.refresh_search(true);
                    return Some(Redraw::View);
                }
                _ => {
                    if let Some(ch) = key.text
                        && !ctrl
                        && !key.modifiers.alt
                    {
                        self.search.push(ch);
                        self.refresh_search(true);
                        return Some(Redraw::View);
                    }
                }
            }
            return Some(Redraw::None);
        }

        let app_cursor = self.sessions[self.active].terminal.application_cursor_keys;
        if let Some(bytes) = key_bytes_for_mode(key.code, key.modifiers, key.mapped, app_cursor) {
            self.close_menu(cx);
            let scrolled = self.sessions[self.active].terminal.scroll_to_bottom();
            if let Some(pty) = self.sessions[self.active].pty.as_ref() {
                let _ = pty.master().write_all(&bytes);
            }
            if scrolled {
                self.scroll_activity = self.scroll_activity.wrapping_add(1);
                return Some(Redraw::View);
            }
        }
        Some(Redraw::None)
    }

    fn on_surface_close(&mut self, surface: SurfaceId, cx: &mut UpdateCx) {
        if surface == CONTEXT_MENU_SURFACE {
            self.close_menu(cx);
        } else {
            cx.quit();
        }
    }

    fn view(&self, cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg> {
        let tab_items: Vec<TabItem<Msg>> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(idx, session)| {
                let label = session
                    .terminal
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("Shell {}", idx + 1));
                TabItem::new(
                    format!("onyx_tab_{}", session.id),
                    label,
                    Msg::SelectTab(idx),
                )
                .with_icon(IconName::Terminal)
                .on_close(Msg::CloseTab(idx))
                .on_hover(Msg::HoverTab(Some(idx)), Msg::HoverTab(None))
            })
            .collect();

        let tabs_node = Tabs::pills(tab_items, self.active)
            .hovered(self.hovered_tab)
            .on_new(Msg::NewTab)
            .build(cx.breakpoint());

        let term = &self.sessions[self.active].terminal;
        let search_query = self
            .searching
            .then(|| Arc::<str>::from(self.search.as_str()));
        let active_match = if self.searching {
            self.search_matches.get(self.search_match_idx).copied()
        } else {
            None
        };
        let grid_widget = TerminalGrid::from_terminal(
            self.sessions[self.active].id,
            term,
            self.cell_size,
            self.selection,
            search_query,
            active_match,
        );
        let grid_node = Node::custom(Arc::new(grid_widget))
            .fill_width()
            .fill_height()
            .key("terminal_grid")
            .on_pointer_down(Msg::PointerDown)
            .on_pointer_drag(Msg::PointerDrag)
            .on_pointer_up(Msg::PointerUp)
            .on_middle_at(Msg::MiddleClick)
            .on_scroll_at(Msg::ScrollUp, Msg::ScrollDown)
            .on_secondary_at(Msg::OpenMenu)
            .on_long_press_at(Msg::OpenMenu);

        let scrollbar_node = Node::scrollbar(
            Scrollbar::vertical(
                term.scroll_offset_from_top() as f32,
                term.rows as f32,
                term.total_lines() as f32,
            )
            .activity(self.scroll_activity)
            .on_scroll_to(Msg::ScrollTo),
        )
        .align_self(Align::End)
        .fill_height()
        .key("terminal_scrollbar");

        let body_stack = Node::stack(Stack::new(vec![grid_node, scrollbar_node]))
            .grow(1.0)
            .fill_width()
            .key("grid_stack");

        let mut children = Vec::with_capacity(3);
        if let Some(tabs) = tabs_node {
            children.push(tabs);
        }
        children.push(body_stack);
        if self.searching {
            children.push(self.view_find_bar());
        }

        let mut root_panel = PanelBox::new(Node::column(Column::new(children)))
            .with_radii(Radii::ZERO)
            .with_glass(WidgetGlass::Onyx);
        if self.drag_over {
            root_panel = root_panel.with_border(ColorToken::Accent);
        }
        Node::panel_box(root_panel)
            .fill_width()
            .fill_height()
            .key("onyx_root")
    }

    fn on_drag_enter(
        &mut self,
        _: SurfaceId,
        _: Point,
        mime_types: &[String],
        _: u32,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if mime_types
            .iter()
            .any(|m| m == crystal_ui::dnd::MIME_URI_LIST)
        {
            self.drag_over = true;
            cx.accept_drag(
                Some(crystal_ui::dnd::MIME_URI_LIST.to_owned()),
                crystal_ui::dnd::action::COPY,
                crystal_ui::dnd::action::COPY,
            );
            Redraw::View
        } else {
            cx.accept_drag(
                None,
                crystal_ui::dnd::action::NONE,
                crystal_ui::dnd::action::NONE,
            );
            Redraw::None
        }
    }

    fn on_drag_leave(&mut self, _: SurfaceId, _: &mut UpdateCx) -> Redraw {
        if std::mem::take(&mut self.drag_over) {
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn on_drop(
        &mut self,
        _: SurfaceId,
        _: Point,
        _: u32,
        paths: Vec<std::path::PathBuf>,
        _: &mut UpdateCx,
    ) -> Redraw {
        self.drag_over = false;
        if !paths.is_empty() {
            let mut quoted = crystal_ui::dnd::shell_quote_paths(&paths);
            quoted.push(' ');
            if let Some(pty) = self.sessions[self.active].pty.as_ref() {
                let _ = pty.master().write_all(quoted.as_bytes());
            }
        }
        Redraw::View
    }

    fn view_surface(&self, surface: SurfaceId, cx: &mut ViewCx<'_, Self::Msg>) -> Node<Self::Msg> {
        if surface == CONTEXT_MENU_SURFACE {
            self.view_context_menu()
        } else {
            self.view(cx)
        }
    }

    fn update(&mut self, msg: Self::Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::SelectTab(idx) => {
                self.close_menu(cx);
                self.select_tab(idx)
            }
            Msg::CloseTab(idx) => {
                self.close_menu(cx);
                self.close_tab(idx, cx)
            }
            Msg::HoverTab(hovered) => {
                if self.hovered_tab != hovered {
                    self.hovered_tab = hovered;
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            Msg::NewTab => {
                self.close_menu(cx);
                self.add_tab()
            }
            Msg::ScrollUp(local) => self.handle_scroll(local, ScrollDirection::Up, cx),
            Msg::ScrollDown(local) => self.handle_scroll(local, ScrollDirection::Down, cx),
            Msg::ScrollTo(fraction) => {
                if self.sessions[self.active]
                    .terminal
                    .scroll_to_fraction(fraction)
                {
                    self.scroll_activity = self.scroll_activity.wrapping_add(1);
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            Msg::PointerDown(local) => {
                self.close_menu(cx);
                let mods = cx.modifiers();
                let session = &self.sessions[self.active];
                let term = &session.terminal;
                if let Some((col, row)) =
                    hit_test_cell(local, self.cell_size, term.columns, term.rows)
                {
                    let abs_line = term.top_abs_line() + row as u64;
                    if mods.ctrl
                        && !mods.shift
                        && let Some(uri) = term.hyperlink_at_abs(abs_line, col).map(str::to_owned)
                    {
                        self.open_hyperlink(&uri);
                        self.selecting = false;
                        self.mouse_button_down = false;
                        return Redraw::None;
                    }
                    if !mods.shift
                        && let Some(bytes) = term.encode_mouse(0, col, row, true)
                    {
                        if let Some(pty) = session.pty.as_ref() {
                            let _ = pty.master().write_all(&bytes);
                        }
                        self.selecting = false;
                        self.mouse_button_down = true;
                        self.last_mouse_cell = Some((col, row));
                        return Redraw::None;
                    }
                    self.selection = Some(((abs_line, col), (abs_line, col)));
                    self.selecting = true;
                    self.mouse_button_down = false;
                    Redraw::View
                } else if self.selection.take().is_some() {
                    self.selecting = false;
                    self.mouse_button_down = false;
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            Msg::PointerDrag(local) => {
                if self.mouse_button_down {
                    let session = &self.sessions[self.active];
                    let term = &session.terminal;
                    if term.mouse_motion
                        && let Some(cell) =
                            hit_test_cell(local, self.cell_size, term.columns, term.rows)
                        && self.last_mouse_cell != Some(cell)
                        && let Some(bytes) = term.encode_mouse(32, cell.0, cell.1, true)
                    {
                        self.last_mouse_cell = Some(cell);
                        if let Some(pty) = session.pty.as_ref() {
                            let _ = pty.master().write_all(&bytes);
                        }
                    }
                    return Redraw::None;
                }
                if !self.selecting {
                    return Redraw::None;
                }
                let term = &self.sessions[self.active].terminal;
                if let Some((col, row)) =
                    hit_test_cell(local, self.cell_size, term.columns, term.rows)
                {
                    let abs_line = term.top_abs_line() + row as u64;
                    if let Some((anchor, prev_end)) = self.selection
                        && prev_end != (abs_line, col)
                    {
                        self.selection = Some((anchor, (abs_line, col)));
                        return Redraw::View;
                    }
                }
                Redraw::None
            }
            Msg::PointerUp(local) => {
                let was_selecting = self.selecting;
                let was_mouse_down = self.mouse_button_down;
                self.selecting = false;
                self.mouse_button_down = false;
                if !was_selecting && was_mouse_down {
                    let session = &self.sessions[self.active];
                    let term = &session.terminal;
                    if let Some((col, row)) =
                        hit_test_cell(local, self.cell_size, term.columns, term.rows)
                        && let Some(bytes) = term.encode_mouse(0, col, row, false)
                    {
                        if let Some(pty) = session.pty.as_ref() {
                            let _ = pty.master().write_all(&bytes);
                        }
                        return Redraw::None;
                    }
                }
                if let Some((a, b)) = self.selection
                    && a == b
                {
                    self.selection = None;
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            Msg::MiddleClick(local) => {
                self.close_menu(cx);
                let shift = cx.modifiers().shift;
                let session = &self.sessions[self.active];
                let term = &session.terminal;
                if !shift
                    && term.mouse_reporting
                    && let Some((col, row)) =
                        hit_test_cell(local, self.cell_size, term.columns, term.rows)
                    && let Some(mut bytes) = term.encode_mouse(1, col, row, true)
                {
                    bytes.extend(term.encode_mouse(1, col, row, false).unwrap_or_default());
                    if let Some(pty) = session.pty.as_ref() {
                        let _ = pty.master().write_all(&bytes);
                    }
                    self.last_mouse_cell = Some((col, row));
                    return Redraw::None;
                }
                cx.request_clipboard();
                Redraw::None
            }
            Msg::OpenMenu(pos) => {
                // An application that tracks the mouse gets the right button unless Shift is held.
                let shift = cx.modifiers().shift;
                let session = &self.sessions[self.active];
                let term = &session.terminal;
                let local = Point::new(pos.x, pos.y - self.tab_bar_offset());
                if !shift
                    && term.mouse_reporting
                    && let Some((col, row)) =
                        hit_test_cell(local, self.cell_size, term.columns, term.rows)
                    && let Some(mut bytes) = term.encode_mouse(2, col, row, true)
                {
                    bytes.extend(term.encode_mouse(2, col, row, false).unwrap_or_default());
                    if let Some(pty) = session.pty.as_ref() {
                        let _ = pty.master().write_all(&bytes);
                    }
                    self.last_mouse_cell = Some((col, row));
                    return Redraw::None;
                }
                self.open_menu(pos, cx);
                Redraw::None
            }
            Msg::MenuCopy => {
                self.close_menu(cx);
                if let Some(text) = self.sessions[self.active]
                    .terminal
                    .selected_text(self.selection)
                {
                    cx.set_clipboard(text);
                }
                Redraw::None
            }
            Msg::MenuPaste => {
                self.close_menu(cx);
                cx.request_clipboard();
                Redraw::None
            }
            Msg::MenuFind => {
                self.close_menu(cx);
                self.open_find();
                Redraw::View
            }
            Msg::FindPrev => {
                self.step_search(SearchDirection::Previous);
                Redraw::View
            }
            Msg::FindNext => {
                self.step_search(SearchDirection::Next);
                Redraw::View
            }
            Msg::FindClose => {
                self.close_find();
                Redraw::View
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_normalizes_newlines_and_brackets_without_escapes() {
        assert_eq!(paste_bytes("a\r\nb\nc", false), b"a\rb\rc".to_vec());
        assert_eq!(
            paste_bytes("x\x1b[201~y", true),
            b"\x1b[200~x[201~y\x1b[201~".to_vec()
        );
    }
    use crystal_renderer::{GlassKind, SoftwareFont, Tokens};
    use crystal_ui::HeadlessSurface;
    use crystal_ui::anim::{SCROLLBAR_FADE_DURATION, SCROLLBAR_HOLD_DURATION};
    use crystal_ui::event::Modifiers;
    use crystal_ui::theme::collect_glass_regions;
    use crystal_ui::tree::WidgetId;
    use std::time::Duration;

    fn test_app(tabs: usize, command: Option<&str>) -> OnyxApp {
        let mut app = OnyxApp::new(command.map(str::to_owned), tabs, false).unwrap();
        app.config = None;
        app.config_watcher = None;
        app
    }

    fn minimal_mono_ttf() -> Vec<u8> {
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12];
        let u16_be = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_be_bytes());
        let i16_be = |b: &mut Vec<u8>, v: i16| b.extend_from_slice(&v.to_be_bytes());
        let u32_be = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_be_bytes());
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 32);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x007E);
        u16_be(&mut cmap, 0xFFFF);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x0020);
        u16_be(&mut cmap, 0xFFFF);
        i16_be(&mut cmap, -31);
        i16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0);

        let mut head = vec![
            0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x5F, 0x0F, 0x3C, 0xF5, 0, 3,
        ];
        u16_be(&mut head, 1000);
        head.resize(54, 0);
        head[51] = 1;

        let mut hhea = vec![0, 1, 0, 0];
        i16_be(&mut hhea, 800);
        i16_be(&mut hhea, -200);
        hhea.resize(34, 0);
        u16_be(&mut hhea, 96);

        let mut hmtx = Vec::new();
        for _ in 0..96 {
            u16_be(&mut hmtx, 600);
            i16_be(&mut hmtx, 0);
        }

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 96);
        maxp.resize(32, 0);

        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", vec![0; 4]),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", vec![0; 97 * 4]),
            (b"maxp", maxp),
        ];
        let mut out = Vec::new();
        u32_be(&mut out, 0x0001_0000);
        u16_be(&mut out, tables.len() as u16);
        u16_be(&mut out, 64);
        u16_be(&mut out, 2);
        u16_be(&mut out, 0);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            u32_be(&mut out, 0);
            u32_be(&mut out, offset as u32);
            u32_be(&mut out, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    fn make_host(width: u32, height: u32, luma: f32) -> (HeadlessSurface<Msg>, OnyxApp) {
        let font = SoftwareFont::from_bytes(minimal_mono_ttf()).unwrap();
        let mut surface = HeadlessSurface::new(width, height, Scale::ONE, font);
        let tokens = Tokens::derive(luma, None, None, true);
        surface.set_tokens(tokens);
        let mut app = test_app(1, Some("true"));
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.on_configure(
            SurfaceId::PRIMARY,
            Size::new(width as f32, height as f32),
            Scale::ONE,
            &surface.text,
            &mut cx,
        );
        (surface, app)
    }

    #[test]
    fn onyx_glass_region_is_declared_once_across_whole_window() {
        let (mut surface, app) = make_host(760, 470, 0.12);
        surface.render_app(&app);
        let regions = collect_glass_regions(
            &surface.surface.tree,
            Scale::ONE,
            crystal_renderer::Rect {
                x: 0,
                y: 0,
                width: 760,
                height: 470,
            },
        );
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].kind, GlassKind::Onyx);
        assert_eq!(regions[0].rect.width, 760);
        assert_eq!(regions[0].rect.height, 470);
    }

    #[test]
    fn terminal_grid_damages_only_changed_row() {
        let (mut surface, mut app) = make_host(760, 470, 0.84);
        app.sessions[0].terminal.feed(b"row 0\r\nrow 1\r\nrow 2");
        surface.render_app(&app);

        // Edit row 3 without moving anything above it: damage covers row 2..3 only, not whole window.
        app.sessions[0].terminal.feed(b"\r\nrow 3");
        let frame = surface.render_app(&app);
        assert_eq!(frame.damage.len(), 1);
        let band = frame.damage[0];
        assert!(
            band.height <= (app.cell_size.height * 2.0 + 4.0) as u32,
            "expected compact row damage, got {band:?}"
        );
        assert!(band.y >= app.cell_size.height as i32);
    }

    #[test]
    fn tabs_hidden_with_one_revealed_with_ctrl_shift_t_and_middle_click_closes() {
        let (mut surface, mut app) = make_host(760, 470, 0.12);
        surface.render_app(&app);
        assert!(
            !surface
                .surface
                .tree
                .contains(WidgetId::from_str("tabs_bar"))
        );

        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        };
        let ev = KeyEvent::new(20, true, ctrl_shift);
        assert_eq!(
            app.on_key(SurfaceId::PRIMARY, &ev, &mut cx),
            Some(Redraw::View)
        );
        assert_eq!(app.sessions.len(), 2);
        assert_eq!(app.active, 1);

        surface.render_app(&app);
        assert!(
            surface
                .surface
                .tree
                .contains(WidgetId::from_str("tabs_bar"))
        );
        let pill_0_id = WidgetId::from_str(&format!("onyx_tab_{}", app.sessions[0].id));
        let pill_0_rect = surface.surface.tree.rect_of(pill_0_id).unwrap();

        // Middle-click tab 0 pill -> closes tab 0 and hides the tab bar again.
        surface.pointer_move(pill_0_rect.x + 12.0, pill_0_rect.center().y);
        surface.pointer_button(PointerButton::Middle, true);
        let msgs = surface.pointer_button(PointerButton::Middle, false);
        assert_eq!(msgs, vec![Msg::CloseTab(0)]);
        for msg in msgs {
            app.update(msg, &mut cx);
        }
        assert_eq!(app.sessions.len(), 1);
        surface.render_app(&app);
        assert!(
            !surface
                .surface
                .tree
                .contains(WidgetId::from_str("tabs_bar"))
        );
    }

    #[test]
    fn scrollback_overlay_scrollbar_appears_on_scroll_and_auto_hides() {
        let (mut surface, mut app) = make_host(760, 470, 0.12);
        for i in 0..80 {
            app.sessions[0]
                .terminal
                .feed(format!("history line {i}\r\n").as_bytes());
        }
        surface.render_app(&app);
        let sb_id = WidgetId::from_str("terminal_scrollbar");
        let idx = surface.surface.tree.index_of(sb_id).unwrap();
        assert_eq!(
            surface
                .surface
                .tree
                .node(idx)
                .unwrap()
                .state
                .scrollbar_opacity
                .value(surface.now),
            0.0
        );

        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_eq!(
            app.update(Msg::ScrollUp(Point::ZERO), &mut cx),
            Redraw::View
        );
        surface.render_app(&app);
        surface.advance(Duration::from_millis(90));
        surface.render_dirty();
        assert!(
            surface
                .surface
                .tree
                .node(idx)
                .unwrap()
                .state
                .scrollbar_opacity
                .value(surface.now)
                > 0.5
        );

        surface.advance(SCROLLBAR_HOLD_DURATION + Duration::from_millis(20));
        surface.render_dirty();
        surface.advance(SCROLLBAR_FADE_DURATION + Duration::from_millis(20));
        surface.render_dirty();
        assert_eq!(
            surface
                .surface
                .tree
                .node(idx)
                .unwrap()
                .state
                .scrollbar_opacity
                .value(surface.now),
            0.0
        );
        assert_eq!(
            surface
                .surface
                .tree
                .next_scrollbar_deadline(surface.now, surface.surface.motion_policy),
            None
        );
    }

    #[test]
    fn context_menu_opens_and_closes_and_super_keys_pass_through() {
        let (mut surface, mut app) = make_host(760, 470, 0.84);
        surface.render_app(&app);

        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        // Super shortcut must never be consumed by Onyx.
        let super_q = KeyEvent::new(
            16,
            true,
            Modifiers {
                super_key: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(app.on_key(SurfaceId::PRIMARY, &super_q, &mut cx), None);

        // Right-click opens popup surface.
        let grid_rect = surface
            .surface
            .tree
            .rect_of(WidgetId::from_str("terminal_grid"))
            .unwrap();
        surface.pointer_move(grid_rect.center().x, grid_rect.center().y);
        surface.pointer_button(PointerButton::Right, true);
        let msgs = surface.pointer_button(PointerButton::Right, false);
        assert_eq!(msgs, vec![Msg::OpenMenu(grid_rect.center())]);
        for msg in msgs {
            app.update(msg, &mut cx);
        }
        assert!(app.menu_open);
        assert_eq!(cx.opened(), vec![CONTEXT_MENU_SURFACE]);

        let surf_w = MENU_WIDTH as u32 + SHADOW_SIDE as u32 * 2;
        let surf_h = MENU_HEIGHT as u32 + SHADOW_TOP as u32 + SHADOW_BOTTOM as u32;
        let mut menu_surface = HeadlessSurface::new(
            surf_w,
            surf_h,
            Scale::ONE,
            SoftwareFont::from_bytes(minimal_mono_ttf()).unwrap(),
        );
        let mut menu_cx = ViewCx::new(
            CONTEXT_MENU_SURFACE,
            &menu_surface.surface.theme,
            Size::new(surf_w as f32, surf_h as f32),
            Scale::ONE,
            Breakpoint::Desktop,
            menu_surface.surface.motion_policy,
        );
        let menu_node = app.view_surface(CONTEXT_MENU_SURFACE, &mut menu_cx);
        let menu_frame = menu_surface.render_node(menu_node);
        assert_eq!(menu_frame.width, surf_w);
        assert_eq!(menu_frame.height, surf_h);

        let mut close_cx = UpdateCx::detached(SurfaceId::PRIMARY);
        let esc = KeyEvent::new(1, true, Modifiers::default());
        assert_eq!(
            app.on_key(SurfaceId::PRIMARY, &esc, &mut close_cx),
            Some(Redraw::View)
        );
        assert!(!app.menu_open);
        assert_eq!(close_cx.closed(), vec![CONTEXT_MENU_SURFACE]);
    }

    #[test]
    fn find_and_selection_copy_work_across_scrollback_and_screen() {
        let (mut surface, mut app) = make_host(760, 470, 0.12);
        for i in 0..40 {
            let line = if i == 2 {
                "early needle here\r\n".to_owned()
            } else {
                format!("filler line {i}\r\n")
            };
            app.sessions[0].terminal.feed(line.as_bytes());
        }
        app.sessions[0].terminal.feed(b"hello world needle");
        surface.render_app(&app);

        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        };
        // Ctrl+Shift+F opens the Find bar.
        assert_eq!(
            app.on_key(
                SurfaceId::PRIMARY,
                &KeyEvent::new(33, true, ctrl_shift),
                &mut cx
            ),
            Some(Redraw::View)
        );
        surface.render_app(&app);
        assert!(
            surface
                .surface
                .tree
                .contains(WidgetId::from_str("find_bar"))
        );

        // Type "needle" (codes: n=49, e=18, e=18, d=32, l=38, e=18).
        for (code, ch) in [
            (49, 'n'),
            (18, 'e'),
            (18, 'e'),
            (32, 'd'),
            (38, 'l'),
            (18, 'e'),
        ] {
            let mut ev = KeyEvent::new(code, true, Modifiers::default());
            ev.text = Some(ch);
            assert_eq!(
                app.on_key(SurfaceId::PRIMARY, &ev, &mut cx),
                Some(Redraw::View)
            );
        }
        assert_eq!(app.search, "needle");
        assert_eq!(app.search_matches.len(), 2);
        assert_eq!(app.search_match_idx, 1);

        // Shift+Enter steps backward to scrollback match #0 and scrolls to reveal it.
        assert_eq!(
            app.on_key(
                SurfaceId::PRIMARY,
                &KeyEvent::new(
                    28,
                    true,
                    Modifiers {
                        shift: true,
                        ..Modifiers::default()
                    },
                ),
                &mut cx,
            ),
            Some(Redraw::View)
        );
        assert_eq!(app.search_match_idx, 0);
        assert!(app.sessions[0].terminal.scroll_from_bottom() > 0);

        // Msg::FindNext wraps forward to match #1, and Msg::FindClose closes.
        assert_eq!(app.update(Msg::FindNext, &mut cx), Redraw::View);
        assert_eq!(app.search_match_idx, 1);
        assert_eq!(app.update(Msg::FindClose, &mut cx), Redraw::View);
        surface.render_app(&app);
        assert!(
            !surface
                .surface
                .tree
                .contains(WidgetId::from_str("find_bar"))
        );

        // Drag selection over "hello" on the bottom screen line and copy with Ctrl+Shift+C.
        app.sessions[0].terminal.scroll_to_bottom();
        surface.render_app(&app);
        let grid_rect = surface
            .surface
            .tree
            .rect_of(WidgetId::from_str("terminal_grid"))
            .unwrap();
        let bottom_row = app.sessions[0].terminal.cursor.1 as f32;
        let y = grid_rect.y + GRID_PADDING.top + (bottom_row + 0.5) * app.cell_size.height;
        let x0 = grid_rect.x + GRID_PADDING.left + 0.5 * app.cell_size.width;
        let x1 = grid_rect.x + GRID_PADDING.left + 4.5 * app.cell_size.width;

        surface.pointer_move(x0, y);
        for msg in surface.pointer_button(PointerButton::Left, true) {
            app.update(msg, &mut cx);
        }
        for msg in surface.pointer_move(x1, y) {
            app.update(msg, &mut cx);
        }
        for msg in surface.pointer_button(PointerButton::Left, false) {
            app.update(msg, &mut cx);
        }

        let mut copy_cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_eq!(
            app.on_key(
                SurfaceId::PRIMARY,
                &KeyEvent::new(46, true, ctrl_shift),
                &mut copy_cx,
            ),
            Some(Redraw::None)
        );
        assert_eq!(copy_cx.clipboard_sets(), vec!["hello"]);
    }

    #[test]
    fn drag_and_drop_accepts_uri_list_and_clears_highlight() {
        let mut app = test_app(1, Some("true"));
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_eq!(
            app.on_drag_enter(
                SurfaceId::PRIMARY,
                Point::new(40.0, 40.0),
                &[crystal_ui::dnd::MIME_URI_LIST.to_owned()],
                crystal_ui::dnd::action::COPY | crystal_ui::dnd::action::MOVE,
                &mut cx,
            ),
            Redraw::View
        );
        assert!(app.drag_over);
        assert_eq!(
            cx.drag_acceptances(),
            vec![(
                Some(crystal_ui::dnd::MIME_URI_LIST),
                crystal_ui::dnd::action::COPY,
                crystal_ui::dnd::action::COPY
            )]
        );
        assert_eq!(app.on_drag_leave(SurfaceId::PRIMARY, &mut cx), Redraw::View);
        assert!(!app.drag_over);
    }

    #[test]
    fn wheel_position_middle_click_and_link_validation_work_with_mouse_reporting() {
        let (mut surface, mut app) = make_host(760, 470, 0.12);
        app.sessions[0]
            .terminal
            .feed(b"\x1b[?1000h\x1b[?1006hhello world");
        surface.render_app(&app);

        let grid_rect = surface
            .surface
            .tree
            .rect_of(WidgetId::from_str("terminal_grid"))
            .unwrap();
        let x = grid_rect.x + GRID_PADDING.left + 3.5 * app.cell_size.width;
        let y = grid_rect.y + GRID_PADDING.top + 1.5 * app.cell_size.height;
        let local = Point::new(x - grid_rect.x, y - grid_rect.y);

        // Wheel at (3, 1) delivers node-local coordinates and updates last_mouse_cell.
        surface.pointer_move(x, y);
        let scroll_msg = surface
            .surface
            .tree
            .scroll_msg_at(Point::new(x, y), true)
            .unwrap();
        assert_eq!(scroll_msg, Msg::ScrollUp(local));
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_eq!(app.update(scroll_msg, &mut cx), Redraw::None);
        assert_eq!(app.last_mouse_cell, Some((3, 1)));

        // Middle-click emits Msg::MiddleClick(local) and reports button 1 when tracking.
        surface.pointer_button(PointerButton::Middle, true);
        let mid_msgs = surface.pointer_button(PointerButton::Middle, false);
        assert_eq!(mid_msgs, vec![Msg::MiddleClick(local)]);
        let mut mid_cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_eq!(
            app.update(Msg::MiddleClick(local), &mut mid_cx),
            Redraw::None
        );
        assert!(!mid_cx.clipboard_requested());

        // Middle-click without mouse reporting requests clipboard paste.
        app.sessions[0].terminal.feed(b"\x1b[?1000l");
        let mut paste_cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_eq!(
            app.update(Msg::MiddleClick(local), &mut paste_cx),
            Redraw::None
        );
        assert!(paste_cx.clipboard_requested());

        // Safe hyperlink scheme validation.
        assert!(is_safe_hyperlink("https://example.com/a?b=1"));
        assert!(is_safe_hyperlink("mailto:test@example.com"));
        assert!(!is_safe_hyperlink("javascript:alert(1)"));
        assert!(!is_safe_hyperlink(""));
    }
}
