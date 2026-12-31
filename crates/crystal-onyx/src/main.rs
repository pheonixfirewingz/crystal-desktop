//! Onyx terminal emulator on `crystal-ui`: adaptive terminal glass, Geist Mono
//! grid with per-row damage, floating pill tabs, auto-hiding overlay
//! scrollbar, 10,000-line bounded scrollback, selection, find, and PTY I/O.

mod grid;
mod pty;
mod terminal;

use crystal_sys::fd::AsFd;
use crystal_ui::anim::MotionPolicy;
use crystal_ui::config::Settings;
#[cfg(test)]
use crystal_ui::event::PointerButton;
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Point, Radii, Scale, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, PanelBox, Stack};
use crystal_ui::text::TextEngine;
use crystal_ui::theme::WidgetGlass;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Divider, EditorPointer, FindBar, FindField, FindKey, FindMsgs, MenuAction, MenuAnchor,
    MenuEvent, MenuItem, MenuResult, MenuSpec, MenuState, Prompt, Scrollbar, TabItem, TabSet, Tabs,
};
use crystal_ui::{
    App, Breakpoint, Redraw, Source, SourceSet, SurfaceId, SurfaceSpec, UpdateCx, ViewCx,
};
use grid::{GRID_PADDING, TERM_FONT_SIZE, TERM_LINE_HEIGHT_MULT, TerminalGrid, hit_test_cell};
use pty::{Session, key_bytes_for_mode};
use std::sync::Arc;
use std::time::{Duration, Instant};
use terminal::SearchMatch;

/// Longest an application may hold a synchronized update (`?2026h`)
/// before the screen is drawn anyway.
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);

/// Open tabs. Each holds a PTY on the one poll set, which keeps room for
/// hyperlink openers and the runner's own descriptors.
const MAX_TABS: usize = 16;

#[derive(Clone, Copy)]
enum ScrollDirection {
    Up,
    Down,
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
    Menu(MenuEvent),
    MenuCopy,
    MenuPaste,
    MenuFind,
    FindPointer(EditorPointer),
    FindPrev,
    FindNext,
    FindClose,
    ClipboardAllow,
    ClipboardDeny,
    ClipboardInside,
    /// Opens the link the notice asks about.
    NoticeConfirm,
    NoticeDismiss,
}

/// A modal note over the terminal.
enum Notice {
    /// A paste larger than the input queue was cut short.
    PasteCut { dropped: usize },
    /// A link whose visible text is not its target, asked about before
    /// it opens, so text naming one site cannot quietly open another.
    OpenLink { text: String, uri: String },
}

/// Whether a link's visible `text` already shows where `uri` goes: the
/// whole target, or the target without its scheme or a trailing slash.
fn link_text_shows_target(text: &str, uri: &str) -> bool {
    let bare = |s: &str| -> String {
        let s = s.trim();
        let s = ["https://", "http://", "mailto:", "file://"]
            .iter()
            .find_map(|scheme| {
                s.get(..scheme.len())
                    .filter(|head| head.eq_ignore_ascii_case(scheme))
                    .map(|_| &s[scheme.len()..])
            })
            .unwrap_or(s);
        s.trim_end_matches('/').to_owned()
    };
    !text.is_empty() && bare(text) == bare(uri)
}

/// A program's first request to set the clipboard (OSC 52), waiting for
/// the user. Anything printed can send one (`cat` of a download, `ssh`
/// output), and the next paste would run it, so each tab asks once.
struct ClipboardAsk {
    session: u32,
    text: String,
}

/// The start of `text` on one line, for the question.
fn clipboard_preview(text: &str) -> String {
    const MAX_CHARS: usize = 80;
    let mut preview: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_CHARS)
        .collect();
    if text.chars().nth(MAX_CHARS).is_some() {
        preview.push('\u{2026}');
    }
    preview
}

/// A spawned hyperlink opener watched on Onyx's single poll set until it exits.
struct Opener {
    id: u32,
    child: std::process::Child,
    exit_fd: crystal_sys::fd::OwnedFd,
}

/// A shell that was hung up (its tab closed or its terminal ended) but has
/// not exited yet. Its descriptor is on the poll set until it does.
struct Reaper {
    id: u32,
    child: crystal_sys::pty::PtyChild,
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
            // Read by the runner (`crystal_ui::config::animations_disabled`).
            "--no-animations" => {}
            "--help" | "-h" => {
                println!("crystal-onyx [--command SHELL-COMMAND] [--tabs 1..8] [--no-animations]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {argument}").into()),
        }
    }

    let app = OnyxApp::new(command, initial_tabs)?;
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Onyx", "crystal.onyx", (760, 470)),
        crystal_ui::RunOptions {
            config: crystal_ui::config::Settings::open()
                .ok()
                .map(|(settings, _)| settings),
            ..crystal_ui::RunOptions::default()
        },
        app,
    )?;
    Ok(())
}

struct OnyxApp {
    command: Option<String>,
    sessions: TabSet<Session>,
    next_session_id: u32,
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
    find: Option<FindBar<SearchMatch>>,
    /// The clipboard read in flight was asked for by the find field.
    paste_to_find: bool,
    scroll_activity: u64,
    menu: Option<MenuState<Msg>>,
    /// The runner's motion policy, for the compact action sheet.
    motion: MotionPolicy,
    openers: Vec<Opener>,
    reapers: Vec<Reaper>,
    clipboard_ask: Option<ClipboardAsk>,
    notice: Option<Notice>,
}

impl OnyxApp {
    fn new(
        command: Option<String>,
        initial_tabs: usize,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut next_session_id = 1u32;
        let mut sessions = Vec::with_capacity(initial_tabs);
        for _ in 0..initial_tabs.min(MAX_TABS) {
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
        let sessions = TabSet::from_vec(sessions, 0, MAX_TABS).ok_or("no tabs")?;
        Ok(Self {
            command,
            sessions,
            next_session_id,
            viewport: Size::new(760.0, 470.0),
            scale: Scale::ONE,
            cell_size: Size::new(7.5, 19.0),
            selection: None,
            selecting: false,
            mouse_button_down: false,
            last_mouse_cell: None,
            sync_deadline: None,
            find: None,
            paste_to_find: false,
            scroll_activity: 0,
            menu: None,
            // Until `on_config`: the session's `--no-animations` alone.
            motion: crystal_ui::config::motion_policy(None),
            openers: Vec::new(),
            reapers: Vec::new(),
            clipboard_ask: None,
            notice: None,
        })
    }

    /// Writes to the active tab; returns how many bytes did not fit.
    fn write_active(&mut self, bytes: &[u8]) -> usize {
        self.sessions.current_mut().write_bytes(bytes)
    }

    fn grid_dimensions(&self) -> (usize, usize) {
        let bp = Breakpoint::from_logical_width(self.viewport.width);
        let tab_h = if self.sessions.len() > 1 {
            Tabs::<Msg>::bar_height(bp)
        } else {
            0.0
        };
        // The bar and the divider above it.
        let find_h = self
            .find
            .as_ref()
            .map_or(0.0, |find| find.bar_height() + 1.0);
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
        if self.find.is_some() {
            self.refresh_search(false);
        }
    }

    fn alloc_source_id(&mut self) -> u32 {
        let id = self.next_session_id;
        self.next_session_id = self.next_session_id.wrapping_add(1).max(1);
        id
    }

    fn open_hyperlink(&mut self, uri: &str) {
        self.openers
            .retain_mut(|opener| matches!(opener.child.try_wait(), Ok(None)));
        if !is_safe_hyperlink(uri) {
            return;
        }
        // Keep tracked openers within `crystal-ui`'s extra-fd poll capacity so
        // every accepted child's exit notification is deliverable (one goes
        // to the runner's configuration watch).
        if self.poll_slots_used() >= crystal_sys::poll::MAX_FDS.saturating_sub(3) {
            return;
        }
        let opener = std::env::var("CRYSTAL_FILE_OPENER").unwrap_or_else(|_| "xdg-open".into());
        let mut cmd = std::process::Command::new(opener);
        cmd.arg(uri)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let Ok(mut child) = crystal_sys::process::spawn(&mut cmd) else {
            return;
        };
        match crystal_sys::process::exit_notifier(&child) {
            Ok(exit_fd) => {
                let id = self.alloc_source_id();
                self.openers.push(Opener { id, child, exit_fd });
            }
            Err(_) => {
                // Without an exit descriptor, terminate and reap immediately
                // rather than leaking a zombie or spawning per-child threads.
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// Descriptors on the poll set: the runner's configuration watch, one
    /// per tab, opener and hung-up shell.
    fn poll_slots_used(&self) -> usize {
        1 + self.sessions.len() + self.openers.len() + self.reapers.len()
    }

    /// Keeps a hung-up shell on the poll set until it exits. Past the poll
    /// set's room, `crystal-sys` reaps it at a later PTY call instead.
    fn keep_reaping(&mut self, child: Option<crystal_sys::pty::PtyChild>) {
        let Some(child) = child else {
            return;
        };
        if self.poll_slots_used() < crystal_sys::poll::MAX_FDS.saturating_sub(3) {
            let id = self.alloc_source_id();
            self.reapers.push(Reaper { id, child });
        }
    }

    fn add_tab(&mut self) -> Redraw {
        if self.sessions.is_full() {
            return Redraw::None;
        }
        let (cols, rows) = self.grid_dimensions();
        let (phys_w, phys_h) = self.phys_grid_size(cols, rows);
        let id = self.alloc_source_id();
        let cwd = self.sessions.current().terminal.cwd.clone();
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
        if self.sessions.open(session).is_err() {
            return Redraw::None;
        }
        self.selection = None;
        self.selecting = false;
        self.close_find();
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
            self.menu = None;
            cx.quit();
            return Redraw::None;
        }
        let was_two = self.sessions.len() == 2;
        if self
            .clipboard_ask
            .as_ref()
            .is_some_and(|ask| ask.session == self.sessions[index].id)
        {
            self.clipboard_ask = None;
        }
        let closed = self.sessions.close(index).and_then(Session::close);
        self.keep_reaping(closed);
        self.selection = None;
        self.selecting = false;
        if was_two {
            self.sync_terminal_size();
        } else if self.find.is_some() {
            self.refresh_search(false);
        }
        Redraw::View
    }

    /// Answers the clipboard question: an allowed tab sets the clipboard
    /// from now on, a refused one never does.
    fn answer_clipboard(&mut self, allow: bool, cx: &mut UpdateCx) -> Redraw {
        let Some(ask) = self.clipboard_ask.take() else {
            return Redraw::None;
        };
        let Some(session) = self.sessions.iter_mut().find(|s| s.id == ask.session) else {
            return Redraw::View;
        };
        session.clipboard_allowed = Some(allow);
        if allow {
            cx.set_clipboard(ask.text);
        }
        Redraw::View
    }

    fn clipboard_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let ask = self.clipboard_ask.as_ref()?;
        let tab = self
            .sessions
            .iter()
            .find(|s| s.id == ask.session)
            .and_then(|s| s.terminal.title.clone())
            .map_or_else(|| "this tab".to_owned(), |t| format!("\u{201c}{t}\u{201d}"));
        let count = ask.text.chars().count();
        Some(
            Prompt {
                title: "Let this tab set the clipboard?".into(),
                message: Some(format!(
                    "A program in {tab} wants to replace the clipboard with                      {count} characters: \u{201c}{}\u{201d}. Your next paste                      would be this text. Allow it only for a program you                      started yourself.",
                    clipboard_preview(&ask.text)
                )),
                icon: Some(IconName::ShieldHalved),
                field: None,
                confirm: Some(("Allow for this tab".into(), Msg::ClipboardAllow)),
                cancel: ("Don't allow".into(), Msg::ClipboardDeny),
                inside: Msg::ClipboardInside,
            }
            .view(cx.viewport(), cx.breakpoint()),
        )
    }

    fn answer_notice(&mut self, confirm: bool) -> Redraw {
        match self.notice.take() {
            Some(Notice::OpenLink { uri, .. }) if confirm => self.open_hyperlink(&uri),
            Some(_) => {}
            None => return Redraw::None,
        }
        Redraw::View
    }

    fn notice_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let prompt = match self.notice.as_ref()? {
            Notice::PasteCut { dropped } => Prompt {
                title: "Paste cut short".into(),
                message: Some(format!(
                    "The program was not reading its input fast enough, so the last \
                     {} of the paste were left out (at most 1 MiB waits to be sent).",
                    crystal_ui::format::format_bytes(*dropped as u64)
                )),
                icon: Some(IconName::Paste),
                field: None,
                confirm: None,
                cancel: ("OK".into(), Msg::NoticeDismiss),
                inside: Msg::ClipboardInside,
            },
            Notice::OpenLink { text, uri } => Prompt {
                title: "Open this link?".into(),
                message: Some(if text.is_empty() {
                    format!("This link goes to {uri}")
                } else {
                    format!(
                        "The text \u{201c}{}\u{201d} links to {uri}",
                        clipboard_preview(text)
                    )
                }),
                icon: Some(IconName::Link),
                field: None,
                confirm: Some(("Open".into(), Msg::NoticeConfirm)),
                cancel: ("Cancel".into(), Msg::NoticeDismiss),
                inside: Msg::ClipboardInside,
            },
        };
        Some(prompt.view(cx.viewport(), cx.breakpoint()))
    }

    fn select_tab(&mut self, index: usize) -> Redraw {
        if !self.sessions.select(index) {
            return Redraw::None;
        }
        self.selection = None;
        self.selecting = false;
        if self.find.is_some() {
            self.refresh_search(false);
        }
        Redraw::View
    }

    fn tab_bar_offset(&self) -> f32 {
        if self.sessions.len() > 1 {
            Tabs::<Msg>::bar_height(Breakpoint::from_logical_width(self.viewport.width))
        } else {
            0.0
        }
    }

    /// Opens the context menu at `point` in window coordinates.
    fn open_menu(&mut self, point: Point, breakpoint: Breakpoint) {
        self.selecting = false;
        let action = |label, glyph, shortcut, msg| {
            MenuItem::Action(MenuAction::new(label, Some(glyph), msg).with_shortcut(shortcut))
        };
        let close = Msg::CloseTab(self.sessions.active());
        let spec = MenuSpec::new(vec![
            action("New tab", IconName::Plus, "Ctrl+Shift+T", Msg::NewTab),
            MenuItem::Separator,
            action("Copy", IconName::Copy, "Ctrl+Shift+C", Msg::MenuCopy),
            action("Paste", IconName::Paste, "Ctrl+Shift+V", Msg::MenuPaste),
            action(
                "Find",
                IconName::MagnifyingGlass,
                "Ctrl+Shift+F",
                Msg::MenuFind,
            ),
            MenuItem::Separator,
            action("Close tab", IconName::Xmark, "Ctrl+Shift+W", close),
        ]);
        self.menu = Some(MenuState::new(
            spec,
            breakpoint,
            MenuAnchor::Point(point),
            Instant::now(),
            self.motion,
        ));
    }

    fn menu_result(&mut self, result: MenuResult<Msg>, cx: &mut UpdateCx) -> Redraw {
        match result {
            MenuResult::Ignored => Redraw::None,
            MenuResult::Changed => Redraw::View,
            MenuResult::Dismiss => {
                self.menu = None;
                Redraw::View
            }
            MenuResult::Action(msg) => {
                self.menu = None;
                self.update(msg, cx);
                Redraw::View
            }
        }
    }

    /// Finds the query again in the active tab. `jump_to_last` starts on
    /// the newest match, as a query being typed does.
    fn refresh_search(&mut self, jump_to_last: bool) {
        let Some(find) = &mut self.find else {
            return;
        };
        let session = self.sessions.current_mut();
        let matches = session
            .terminal
            .search(&mut session.search, &find.query_text());
        let active = if jump_to_last {
            matches.len().checked_sub(1)
        } else {
            Some(find.active().unwrap_or(0))
        };
        find.set_matches(matches, active);
        if let Some(target) = find.active_match().map(|m| m.abs_line)
            && session.terminal.scroll_to_abs_line(target)
        {
            self.scroll_activity = self.scroll_activity.wrapping_add(1);
        }
    }

    fn open_find(&mut self) {
        match &self.find {
            Some(find) => find.set_query(""),
            None => {
                self.find = Some(FindBar::new(String::new(), false));
                self.sync_terminal_size();
            }
        }
        if let Some(find) = &mut self.find {
            find.set_matches(Vec::new(), None);
            find.query().set_focus(true);
        }
    }

    fn close_find(&mut self) {
        if let Some(find) = self.find.take() {
            find.query().set_focus(false);
            self.sync_terminal_size();
        }
    }

    fn step_search(&mut self, forward: bool) {
        let Some(target) = self
            .find
            .as_mut()
            .and_then(|find| find.step(forward))
            .map(|m| m.abs_line)
        else {
            return;
        };
        if self
            .sessions
            .current_mut()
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
        let shift = cx.modifiers().shift;
        let session = self.sessions.current_mut();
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
            self.write_active(&bytes);
            Redraw::None
        } else if !shift && session.terminal.on_alt_screen() {
            let bytes = if session.terminal.application_cursor_keys {
                app_key
            } else {
                normal_key
            };
            self.write_active(bytes);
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

    /// Asks for the clipboard to paste into the terminal.
    fn request_paste(&mut self, cx: &mut UpdateCx) {
        self.paste_to_find = false;
        cx.request_clipboard();
    }

    /// The find bar at the bottom, on the terminal's own glass.
    fn view_find_bar(find: &FindBar<SearchMatch>) -> Node<Msg> {
        let bar = find
            .view(FindMsgs {
                query: Msg::FindPointer,
                previous: Msg::FindPrev,
                next: Msg::FindNext,
                close: Msg::FindClose,
            })
            .placeholder("Find in terminal…")
            .focus(Some(FindField::Query))
            .inline(true)
            .node();
        Node::column(vec![Node::divider(Divider::horizontal()), bar]).fill_width()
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
        let terminal = &self.sessions.current().terminal;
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

    fn init(&mut self, _: &mut UpdateCx) -> Redraw {
        let mut any = false;
        let active = self.sessions.active();
        for (idx, session) in self.sessions.iter_mut().enumerate() {
            if session.pump() && idx == active {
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

    fn on_config(&mut self, config: &Settings, _cx: &mut UpdateCx) -> Redraw {
        self.motion = config.motion_policy();
        Redraw::None
    }

    fn on_clipboard(&mut self, text: String, _cx: &mut UpdateCx) -> Redraw {
        if std::mem::take(&mut self.paste_to_find)
            && let Some(find) = &self.find
        {
            let pasted = find.query().paste(&text);
            if pasted.changed {
                self.refresh_search(true);
            }
            return pasted.redraw();
        }
        let terminal = &mut self.sessions.current_mut().terminal;
        let scrolled = terminal.scroll_to_bottom();
        let bytes = paste_bytes(&text, terminal.bracketed_paste);
        let dropped = self.write_active(&bytes);
        if dropped > 0 {
            self.notice = Some(Notice::PasteCut { dropped });
            return Redraw::View;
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
        for session in &self.sessions {
            if let Some(fd) = session.master_fd() {
                // Queued input wakes Onyx when the PTY has room for it.
                set.push(Source::new(session.id, fd).or_writable(session.has_pending_write()));
            }
        }
        for opener in &self.openers {
            set.push(Source::new(opener.id, opener.exit_fd.as_fd()));
        }
        for reaper in &self.reapers {
            set.push(Source::new(reaper.id, reaper.child.as_fd()));
        }
        set
    }

    fn on_source(&mut self, source_id: u32, cx: &mut UpdateCx) -> Redraw {
        if let Some(pos) = self.openers.iter().position(|o| o.id == source_id) {
            let mut opener = self.openers.swap_remove(pos);
            let _ = opener.child.wait();
            return Redraw::None;
        }
        if let Some(pos) = self.reapers.iter().position(|r| r.id == source_id) {
            let reaper = self.reapers.swap_remove(pos);
            // Readable means exited; keep it should the poll have woken early.
            if let Some(child) = reaper.child.reap() {
                self.reapers.push(Reaper { child, ..reaper });
            }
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
        let mut asked = false;
        if let Some(text) = session.terminal.clipboard_request.take() {
            match session.clipboard_allowed {
                Some(true) => cx.set_clipboard(text),
                Some(false) => {}
                // One question at a time; a later request from the same
                // tab replaces the text.
                None => match &mut self.clipboard_ask {
                    Some(ask) if ask.session == session.id => ask.text = text,
                    Some(_) => {}
                    None => {
                        self.clipboard_ask = Some(ClipboardAsk {
                            session: session.id,
                            text,
                        });
                        asked = true;
                    }
                },
            }
        }
        let synchronized = session.terminal.synchronized;
        let exited_child = session.take_exited_child();
        self.keep_reaping(exited_child);
        let tab_bar_visible = self.sessions.len() > 1;
        let active = self.sessions.active();
        if idx == active && received && synchronized {
            // Mid-update: draw once the application ends it or the timeout passes.
            self.sync_deadline
                .get_or_insert_with(|| Instant::now() + SYNC_TIMEOUT);
            Redraw::None
        } else if idx == active && received {
            self.sync_deadline = None;
            if self
                .find
                .as_ref()
                .is_some_and(|find| !find.query().with_text(str::is_empty))
            {
                self.refresh_search(false);
            }
            Redraw::View
        } else if (tab_bar_visible && title_changed) || asked {
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let menu = self
            .menu
            .as_ref()
            .and_then(|menu| menu.next_deadline(self.motion));
        self.sync_deadline.into_iter().chain(menu).min()
    }

    fn on_deadline(&mut self, now: Instant, _cx: &mut UpdateCx) -> Redraw {
        let mut redraw = Redraw::None;
        if let Some(menu) = &mut self.menu
            && menu.advance(now, self.motion)
        {
            redraw = Redraw::View;
        }
        match self.sync_deadline {
            Some(deadline) if deadline <= now => {
                self.sync_deadline = None;
                Redraw::View
            }
            _ => redraw,
        }
    }

    fn on_keyboard_focus(&mut self, focused: bool, _cx: &mut UpdateCx) -> Redraw {
        let redraw = match &self.find {
            Some(find) => {
                find.query().set_focus(focused);
                Redraw::View
            }
            None => Redraw::None,
        };
        if self.sessions.current().terminal.focus_events {
            let report: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            self.write_active(report);
        }
        redraw
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if key.modifiers.super_key {
            return None;
        }
        if !key.pressed {
            return Some(Redraw::None);
        }
        // The clipboard question is modal: keys answer it, never reach the
        // program that asked.
        if self.clipboard_ask.is_some() {
            return Some(match key.key {
                Key::Enter => self.answer_clipboard(true, cx),
                Key::Escape => self.answer_clipboard(false, cx),
                _ => Redraw::None,
            });
        }
        if self.notice.is_some() {
            return Some(match key.key {
                Key::Enter => self.answer_notice(true),
                Key::Escape => self.answer_notice(false),
                _ => Redraw::None,
            });
        }
        if let Some(menu) = &mut self.menu {
            match menu.key(key, Instant::now(), self.motion) {
                // Any other key goes on to the terminal and closes the menu.
                MenuResult::Ignored => self.menu = None,
                result => return Some(self.menu_result(result, cx)),
            }
        }

        let ctrl = key.modifiers.ctrl;
        let shift = key.modifiers.shift;
        if ctrl && shift && key.is_shortcut('t') {
            return Some(self.add_tab());
        }
        if ctrl && shift && key.is_shortcut('w') {
            return Some(self.close_tab(self.sessions.active(), cx));
        }
        // Ctrl+PageUp and Ctrl+PageDown stay with the terminal's programs.
        if key.key == Key::Tab
            && let Some(next) = self.sessions.switch_key(key)
        {
            return Some(self.select_tab(next));
        }
        if ctrl && shift && key.is_shortcut('c') {
            if let Some(text) = self
                .sessions
                .current()
                .terminal
                .selected_text(self.selection)
            {
                cx.set_clipboard(text);
            }
            return Some(Redraw::None);
        }
        if ctrl && shift && key.is_shortcut('v') {
            self.request_paste(cx);
            return Some(Redraw::None);
        }
        if ctrl && shift && key.is_shortcut('f') {
            self.open_find();
            return Some(Redraw::View);
        }
        if shift && matches!(key.key, Key::PageUp | Key::PageDown | Key::Home | Key::End) {
            let terminal = &mut self.sessions.current_mut().terminal;
            let half = (terminal.rows / 2).max(1);
            let changed = match key.key {
                Key::PageUp => terminal.scroll_up(half),
                Key::PageDown => terminal.scroll_down(half),
                Key::Home => terminal.scroll_to_top(),
                Key::End => terminal.scroll_to_bottom(),
                _ => false,
            };
            if changed {
                self.scroll_activity = self.scroll_activity.wrapping_add(1);
                return Some(Redraw::View);
            }
            return Some(Redraw::None);
        }

        if let Some(find) = &self.find {
            // A paste the field asks for lands in the field.
            self.paste_to_find = true;
            let redraw = match find.key(key, FindField::Query, cx) {
                FindKey::Close => {
                    self.close_find();
                    Redraw::View
                }
                FindKey::Next | FindKey::Previous => {
                    self.step_search(!key.modifiers.shift);
                    Redraw::View
                }
                FindKey::Edit(result) => {
                    if result.changed {
                        self.refresh_search(true);
                    }
                    result.redraw()
                }
                FindKey::Replace | FindKey::Focus(_) => Redraw::None,
            };
            return Some(redraw);
        }

        let app_cursor = self.sessions.current().terminal.application_cursor_keys;
        if let Some(bytes) = key_bytes_for_mode(key.code, key.modifiers, key.mapped, app_cursor) {
            let scrolled = self.sessions.current_mut().terminal.scroll_to_bottom();
            self.write_active(&bytes);
            if scrolled {
                self.scroll_activity = self.scroll_activity.wrapping_add(1);
                return Some(Redraw::View);
            }
        }
        Some(Redraw::None)
    }

    fn on_surface_close(&mut self, _: SurfaceId, cx: &mut UpdateCx) {
        cx.quit();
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

        let tabs_node = Tabs::pills(tab_items, self.sessions.active())
            .hovered(self.sessions.hovered())
            .on_new(Msg::NewTab)
            .build(cx.breakpoint());

        let term = &self.sessions.current().terminal;
        let search_query = self
            .find
            .as_ref()
            .map(|find| find.query().with_text(|query| Arc::<str>::from(query)));
        let active_match = self
            .find
            .as_ref()
            .and_then(|find| find.active_match().copied());
        let grid_widget = TerminalGrid::from_terminal(
            self.sessions.current().id,
            term,
            self.cell_size,
            self.scale,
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
        if let Some(find) = &self.find {
            children.push(Self::view_find_bar(find));
        }

        let root_panel = PanelBox::new(Node::column(children))
            .with_radii(Radii::ZERO)
            .with_glass(WidgetGlass::Onyx);
        let mut layers = vec![
            Node::panel_box(root_panel)
                .fill_width()
                .fill_height()
                .key("onyx_root"),
        ];
        if let Some(menu) = &self.menu {
            layers.push(menu.view(cx.viewport(), Msg::Menu));
        }
        layers.extend(self.clipboard_prompt(cx));
        layers.extend(self.notice_prompt(cx));
        Node::stack(Stack::new(layers).with_align(Align::Start, Align::Start))
            .fill_width()
            .fill_height()
    }

    fn accepts_files(&self) -> bool {
        true
    }

    fn on_files(&mut self, paths: Vec<std::path::PathBuf>, _: &mut UpdateCx) -> Redraw {
        let mut quoted = crystal_ui::dnd::shell_quote_paths(&paths);
        quoted.push(' ');
        self.write_active(quoted.as_bytes());
        Redraw::View
    }

    fn update(&mut self, msg: Self::Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::SelectTab(idx) => self.select_tab(idx),
            Msg::CloseTab(idx) => self.close_tab(idx, cx),
            Msg::HoverTab(hovered) => {
                if self.sessions.set_hovered(hovered) {
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            Msg::NewTab => self.add_tab(),
            Msg::ScrollUp(local) => self.handle_scroll(local, ScrollDirection::Up, cx),
            Msg::ScrollDown(local) => self.handle_scroll(local, ScrollDirection::Down, cx),
            Msg::ScrollTo(fraction) => {
                if self
                    .sessions
                    .current_mut()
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
                let mods = cx.modifiers();
                let session = self.sessions.current();
                let term = &session.terminal;
                if let Some((col, row)) =
                    hit_test_cell(local, self.cell_size, term.columns, term.rows)
                {
                    let abs_line = term.top_abs_line() + row as u64;
                    if mods.ctrl
                        && !mods.shift
                        && let Some(uri) = term.hyperlink_at_abs(abs_line, col).map(str::to_owned)
                    {
                        let text = term
                            .hyperlink_text_at_abs(abs_line, col)
                            .unwrap_or_default();
                        self.selecting = false;
                        self.mouse_button_down = false;
                        if !is_safe_hyperlink(&uri) {
                            return Redraw::None;
                        }
                        if link_text_shows_target(&text, &uri) {
                            self.open_hyperlink(&uri);
                            return Redraw::None;
                        }
                        self.notice = Some(Notice::OpenLink { text, uri });
                        return Redraw::View;
                    }
                    if !mods.shift
                        && let Some(bytes) = term.encode_mouse(0, col, row, true)
                    {
                        self.write_active(&bytes);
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
                    let session = self.sessions.current();
                    let term = &session.terminal;
                    if term.mouse_motion
                        && let Some(cell) =
                            hit_test_cell(local, self.cell_size, term.columns, term.rows)
                        && self.last_mouse_cell != Some(cell)
                        && let Some(bytes) = term.encode_mouse(32, cell.0, cell.1, true)
                    {
                        self.last_mouse_cell = Some(cell);
                        self.write_active(&bytes);
                    }
                    return Redraw::None;
                }
                if !self.selecting {
                    return Redraw::None;
                }
                let term = &self.sessions.current().terminal;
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
                    let session = self.sessions.current();
                    let term = &session.terminal;
                    if let Some((col, row)) =
                        hit_test_cell(local, self.cell_size, term.columns, term.rows)
                        && let Some(bytes) = term.encode_mouse(0, col, row, false)
                    {
                        self.write_active(&bytes);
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
                let shift = cx.modifiers().shift;
                let session = self.sessions.current();
                let term = &session.terminal;
                if !shift
                    && term.mouse_reporting
                    && let Some((col, row)) =
                        hit_test_cell(local, self.cell_size, term.columns, term.rows)
                    && let Some(mut bytes) = term.encode_mouse(1, col, row, true)
                {
                    bytes.extend(term.encode_mouse(1, col, row, false).unwrap_or_default());
                    self.write_active(&bytes);
                    self.last_mouse_cell = Some((col, row));
                    return Redraw::None;
                }
                self.request_paste(cx);
                Redraw::None
            }
            Msg::OpenMenu(pos) => {
                // An application that tracks the mouse gets the right button unless Shift is held.
                let shift = cx.modifiers().shift;
                let session = self.sessions.current();
                let term = &session.terminal;
                let local = Point::new(pos.x, pos.y - self.tab_bar_offset());
                if !shift
                    && term.mouse_reporting
                    && let Some((col, row)) =
                        hit_test_cell(local, self.cell_size, term.columns, term.rows)
                    && let Some(mut bytes) = term.encode_mouse(2, col, row, true)
                {
                    bytes.extend(term.encode_mouse(2, col, row, false).unwrap_or_default());
                    self.write_active(&bytes);
                    self.last_mouse_cell = Some((col, row));
                    return Redraw::None;
                }
                let point = cx
                    .pointer()
                    .unwrap_or(Point::new(pos.x, pos.y + self.tab_bar_offset()));
                let breakpoint = cx
                    .breakpoint()
                    .unwrap_or(Breakpoint::from_logical_width(self.viewport.width));
                self.open_menu(point, breakpoint);
                Redraw::View
            }
            Msg::Menu(event) => {
                let Some(menu) = &mut self.menu else {
                    return Redraw::None;
                };
                let result = menu.update(event, Instant::now(), self.motion);
                self.menu_result(result, cx)
            }
            Msg::MenuCopy => {
                if let Some(text) = self
                    .sessions
                    .current()
                    .terminal
                    .selected_text(self.selection)
                {
                    cx.set_clipboard(text);
                }
                Redraw::None
            }
            Msg::MenuPaste => {
                self.request_paste(cx);
                Redraw::None
            }
            Msg::MenuFind => {
                self.open_find();
                Redraw::View
            }
            Msg::FindPointer(event) => {
                let Some(find) = &self.find else {
                    return Redraw::None;
                };
                find.query().set_focus(true);
                find.query().pointer(event, cx.modifiers().shift)
            }
            Msg::FindPrev => {
                self.step_search(false);
                Redraw::View
            }
            Msg::FindNext => {
                self.step_search(true);
                Redraw::View
            }
            Msg::FindClose => {
                self.close_find();
                Redraw::View
            }
            Msg::ClipboardAllow => self.answer_clipboard(true, cx),
            Msg::ClipboardDeny => self.answer_clipboard(false, cx),
            Msg::ClipboardInside => Redraw::None,
            Msg::NoticeConfirm => self.answer_notice(true),
            Msg::NoticeDismiss => self.answer_notice(false),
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
        OnyxApp::new(command.map(str::to_owned), tabs).unwrap()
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
        make_host_with(font, width, height, luma)
    }

    fn make_host_with(
        font: SoftwareFont,
        width: u32,
        height: u32,
        luma: f32,
    ) -> (HeadlessSurface<Msg>, OnyxApp) {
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

    /// Output that scrolls the screen, the wheel, and a selection.
    #[test]
    fn a_scrolled_screen_matches_one_drawn_afresh() {
        let open = SoftwareFont::open_default;
        if open().is_err() {
            return;
        }
        let mut moves = 0;
        for lightness in [0.1, 0.9] {
            let (mut surface, mut app) = make_host_with(open().unwrap(), 760, 470, lightness);
            surface.render_app(&app);
            for step in 0..90u64 {
                let terminal = &mut app.sessions[0].terminal;
                match step * 7 % 5 {
                    0 | 1 => {
                        for line in 0..=step % 4 {
                            let text = format!("\r\n\x1b[3{}m{step} gÅ_{line}\x1b[0m |", step % 8);
                            terminal.feed(text.as_bytes());
                        }
                    }
                    2 => drop(terminal.scroll_up(3)),
                    3 => drop(terminal.scroll_down(2)),
                    _ => {
                        let top = terminal.top_abs_line();
                        app.selection = Some(((top + step % 9, 2), (top + 9, 4)));
                    }
                }
                let before = surface.pixels().to_vec();
                let frame = surface.render_app(&app);
                moves += u32::from(frame.scrolled.is_some());
                let drawn = surface.pixels().to_vec();
                let told = |at: usize| {
                    let pixel = crystal_renderer::Rect {
                        x: (at % 760) as i32,
                        y: (at / 760) as i32,
                        width: 1,
                        height: 1,
                    };
                    frame.damage.iter().any(|r| r.intersect(pixel).is_some())
                };
                let differs = |&at: &usize| before[at] != drawn[at];
                assert!((0..drawn.len()).filter(differs).all(told), "step {step}");
                let (mut fresh, _) = make_host_with(open().unwrap(), 760, 470, lightness);
                fresh.render_app(&app);
                let wrong = drawn.iter().zip(fresh.pixels()).position(|(a, b)| a != b);
                // The scrollbar shows for a while where the screen moved.
                let wrong = wrong.filter(|at| at % 760 < 740);
                assert_eq!(wrong.map(|at| (at % 760, at / 760)), None, "step {step}");
            }
        }
        assert!(moves > 40, "only {moves} frames moved pixels");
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
        assert_eq!(app.sessions.active(), 1);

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

        // Right-click opens the shared context menu inside the window.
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
        assert!(app.menu.is_some());
        surface.render_app(&app);
        let menu = surface
            .surface
            .tree
            .rect_of(WidgetId::from_str("context-0"))
            .unwrap();
        assert!(menu.right() <= 760.0 && menu.bottom() <= 470.0);

        // Down then Enter picks the first row, New tab.
        let down = KeyEvent::new(108, true, Modifiers::default());
        assert_eq!(
            app.on_key(SurfaceId::PRIMARY, &down, &mut cx),
            Some(Redraw::View)
        );
        let enter = KeyEvent::new(28, true, Modifiers::default());
        assert_eq!(
            app.on_key(SurfaceId::PRIMARY, &enter, &mut cx),
            Some(Redraw::View)
        );
        assert!(app.menu.is_none());
        assert_eq!(app.sessions.len(), 2);

        // Escape closes a menu opened near the corner, which stays inside.
        app.update(Msg::OpenMenu(Point::new(750.0, 460.0)), &mut cx);
        surface.render_app(&app);
        let menu = surface
            .surface
            .tree
            .rect_of(WidgetId::from_str("context-0"))
            .unwrap();
        assert!(menu.right() <= 760.0 && menu.bottom() <= 470.0);
        let esc = KeyEvent::new(1, true, Modifiers::default());
        assert_eq!(
            app.on_key(SurfaceId::PRIMARY, &esc, &mut cx),
            Some(Redraw::View)
        );
        assert!(app.menu.is_none());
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
        let find = app.find.as_ref().unwrap();
        assert_eq!(find.query_text(), "needle");
        assert_eq!(find.matches().len(), 2);
        assert_eq!(find.active(), Some(1));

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
        assert_eq!(app.find.as_ref().unwrap().active(), Some(0));
        assert!(app.sessions[0].terminal.scroll_from_bottom() > 0);

        // Msg::FindNext wraps forward to match #1, and Msg::FindClose closes.
        assert_eq!(app.update(Msg::FindNext, &mut cx), Redraw::View);
        assert_eq!(app.find.as_ref().unwrap().active(), Some(1));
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
    fn osc_52_asks_once_per_tab_before_setting_the_clipboard() {
        let mut app = test_app(2, Some("sleep 5"));
        let (first, second) = (app.sessions[0].id, app.sessions[1].id);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.sessions[0].terminal.feed(b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(app.on_source(first, &mut cx), Redraw::View);
        assert!(cx.clipboard_sets().is_empty());
        // Typing does not reach the program while the question shows.
        let typed = KeyEvent::new(30, true, crystal_ui::event::Modifiers::default());
        assert_eq!(
            app.on_key(SurfaceId::PRIMARY, &typed, &mut cx),
            Some(Redraw::None)
        );
        assert!(app.clipboard_ask.is_some());
        app.update(Msg::ClipboardAllow, &mut cx);
        assert_eq!(cx.clipboard_sets(), vec!["hello"]);
        // Allowed: later requests from that tab go straight through.
        let mut later = UpdateCx::detached(SurfaceId::PRIMARY);
        app.sessions[0].terminal.feed(b"\x1b]52;c;aGk=\x07");
        app.on_source(first, &mut later);
        assert_eq!(later.clipboard_sets(), vec!["hi"]);
        assert!(app.clipboard_ask.is_none());
        // Another tab asks for itself; refused, it never sets it.
        let mut refused = UpdateCx::detached(SurfaceId::PRIMARY);
        app.sessions[1].terminal.feed(b"\x1b]52;c;aGk=\x07");
        app.on_source(second, &mut refused);
        app.update(Msg::ClipboardDeny, &mut refused);
        app.sessions[1].terminal.feed(b"\x1b]52;c;aGk=\x07");
        app.on_source(second, &mut refused);
        assert!(refused.clipboard_sets().is_empty());
        assert!(app.clipboard_ask.is_none());
        assert_eq!(clipboard_preview("a\nb"), "a b");
    }

    #[test]
    fn link_text_shows_target_only_when_it_names_it() {
        assert!(link_text_shows_target(
            "https://a.example/",
            "https://a.example"
        ));
        assert!(link_text_shows_target(
            "a.example/docs",
            "https://a.example/docs"
        ));
        assert!(link_text_shows_target(
            "me@a.example",
            "mailto:me@a.example"
        ));
        assert!(!link_text_shows_target(
            "bank.example",
            "https://evil.example"
        ));
        assert!(!link_text_shows_target("", "https://a.example"));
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
