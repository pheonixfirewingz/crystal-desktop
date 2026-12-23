mod library;
mod view;

use crystal_config::{ConfigStore, ConfigWatcher};
use crystal_sys::fs::write_atomic;
use crystal_sys::{fd::AsFd, fs};
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    EditResult, EditorPointer, FileChooser, FileChooserEvent, FileChooserMsg, FileFilter, TextArea,
    TextField, TextStats,
};
use crystal_ui::{
    App, Breakpoint, Redraw, RunOptions, Source, SourceSet, UpdateCx, ViewCx, run_with_options,
};
use library::{
    BerylState, MAX_DISCARDED, MAX_TABS, NOTE_LIMIT, NoteEntry, SessionData, SessionLock,
    SessionTab, default_note_path, delete_note, filename, format_date, highest_scratch_backup,
    home_dir, load_scratch, load_session, lock_session, notes_dir, now_unix_secs, open_note,
    remove_scratch, rename_note, reserve_scratch, save_scratch, save_session, scan_notes,
    session_dir_path, state_file_path,
};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const APP_ID: &str = "crystal.beryl";
const AUTOSAVE: Duration = Duration::from_secs(1);
/// Longer autosave debounce in Power saver to reduce SSD writes and fsyncs.
const POWER_SAVER_AUTOSAVE: Duration = Duration::from_secs(5);
/// How long to wait before retrying a session backup that failed to write.
const SESSION_RETRY: Duration = Duration::from_secs(30);
/// Slots tried before a new scratch tab takes one it could not reserve.
const MAX_SCRATCH_PROBES: usize = 64;

/// What saving every tab before the window closes achieved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveAll {
    Saved,
    /// A file could not be written; the window must stay open.
    FileFailed,
    /// Scratch drafts or the session index could not be written.
    DraftsFailed,
}

/// The scratch id after `id`, wrapping past the counter limit.
fn next_scratch(id: u64) -> u64 {
    id.checked_add(1).unwrap_or(1)
}

fn scratch_in_use(tabs: &[Tab], id: u64) -> bool {
    tabs.iter().any(|tab| tab.scratch_id == Some(id))
}

/// Reserves a free scratch slot by creating its empty backup exclusively,
/// so it never belongs to a leftover draft. `None` when every probed slot
/// was taken or could not be created.
fn reserve_slot(next: &mut u64, session_dir: &Path, tabs: &[Tab]) -> Option<u64> {
    let mut candidate = *next;
    for _ in 0..MAX_SCRATCH_PROBES {
        let id = candidate;
        candidate = next_scratch(id);
        if !scratch_in_use(tabs, id) && matches!(reserve_scratch(session_dir, id), Ok(true)) {
            *next = candidate;
            return Some(id);
        }
    }
    None
}

/// A scratch tab for a fresh slot. When no slot can be reserved the tab
/// holds a placeholder id and starts dirty: no backup is written, no index
/// lists it, and nothing is removed for it until a later session write
/// reserves a real slot.
fn new_scratch(
    next: &mut u64,
    session_dir: &Path,
    persist: bool,
    tabs: &[Tab],
    tab_id: u64,
    title: String,
    line_numbers: bool,
) -> Tab {
    let reserved = if persist {
        reserve_slot(next, session_dir, tabs)
    } else {
        None
    };
    let id = reserved.unwrap_or_else(|| {
        // At most MAX_TABS ids are in use, so this ends.
        let mut id = *next;
        while scratch_in_use(tabs, id) {
            id = next_scratch(id);
        }
        if !persist {
            *next = next_scratch(id);
        }
        id
    });
    let mut tab = Tab::scratch(tab_id, id, title, String::new(), line_numbers);
    if persist && reserved.is_none() {
        tab.reserved = false;
        tab.dirty = true;
    }
    tab
}

// Linux evdev key codes (input-event-codes.h) not yet named in crystal_ui::event::Key.
const KEY_W: u32 = 17;
const KEY_T: u32 = 20;
const KEY_O: u32 = 24;
const KEY_S: u32 = 31;
const KEY_D: u32 = 32;
const KEY_F: u32 = 33;
const KEY_G: u32 = 34;
const KEY_H: u32 = 35;
const KEY_L: u32 = 38;
const KEY_B: u32 = 48;
const KEY_N: u32 = 49;
const KEY_F2: u32 = 60;
const KEY_F3: u32 = 61;

struct Paths {
    notes_dir: PathBuf,
    default_note: PathBuf,
    state: PathBuf,
    session: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusTarget {
    Editor,
    SidebarFilter,
    FindQuery,
    FindReplace,
    PromptField,
}

#[derive(Clone)]
pub(crate) enum Message {
    Noop,
    EditorPointer(EditorPointer),
    FilterPointer(EditorPointer),
    FindQueryPointer(EditorPointer),
    FindReplacePointer(EditorPointer),
    PromptPointer(EditorPointer),
    SelectTab(usize),
    CloseTab(usize),
    HoverTab(Option<usize>),
    NewTab,
    OpenNoteInTab(PathBuf),
    ToggleSidebar,
    SidebarScroll(f32),
    ClearFilter,
    RefreshNotes,
    OpenChooser,
    Chooser(FileChooserMsg),
    Undo,
    Redo,
    ToggleLineNumbers,
    TogglePin,
    ToggleCheckbox,
    ToggleFind(bool),
    ToggleReplaceRow,
    ToggleFindCase,
    FindNext,
    FindPrev,
    ReplaceCurrent,
    ReplaceAll,
    CloseFind,
    StartRename,
    StartGoToLine,
    StartDelete,
    ShowInfo,
    FocusPrompt,
    ConfirmOverlay,
    DismissOverlay,
    DismissError,
    SaveExplicit,
}

impl From<FileChooserMsg> for Message {
    fn from(msg: FileChooserMsg) -> Self {
        Self::Chooser(msg)
    }
}

pub(crate) struct FindState {
    pub(crate) query: TextField,
    pub(crate) replace: TextField,
    pub(crate) show_replace: bool,
    pub(crate) case_sensitive: bool,
    pub(crate) matches: Vec<Range<usize>>,
    pub(crate) active: Option<usize>,
}

impl FindState {
    fn new(initial_query: String, show_replace: bool) -> Self {
        Self {
            query: TextField::new(initial_query),
            replace: TextField::new(String::new()),
            show_replace,
            case_sensitive: false,
            matches: Vec::new(),
            active: None,
        }
    }
}

pub(crate) enum Overlay {
    Open(Box<FileChooser>),
    Rename(TextField),
    SaveAs(TextField),
    GoToLine(TextField),
    DeleteConfirm,
    Info,
}

pub(crate) struct Tab {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) destination: Option<PathBuf>,
    scratch_id: Option<u64>,
    /// Whether this process holds `scratch_id`'s backup slot. An unreserved
    /// id is a placeholder that is never written, listed, or removed.
    reserved: bool,
    pub(crate) editor: TextArea,
    pub(crate) cached_stats: (u64, TextStats),
    pub(crate) dirty: bool,
    save_at: Option<Instant>,
}

impl Tab {
    fn from_file(id: u64, path: PathBuf, line_numbers: bool) -> io::Result<Self> {
        let (destination, editor) = open_note(&path)?;
        editor.set_line_numbers(line_numbers);
        let cached_stats = (editor.revision(), editor.stats());
        let title = filename(&path);
        Ok(Self {
            id,
            title,
            path: Some(path),
            destination: Some(destination),
            scratch_id: None,
            reserved: false,
            editor,
            cached_stats,
            dirty: false,
            save_at: None,
        })
    }

    fn scratch(id: u64, scratch_id: u64, title: String, text: String, line_numbers: bool) -> Self {
        let editor = TextArea::new(text, NOTE_LIMIT);
        editor.set_line_numbers(line_numbers);
        let cached_stats = (editor.revision(), editor.stats());
        Self {
            id,
            title,
            path: None,
            destination: None,
            scratch_id: Some(scratch_id),
            reserved: true,
            editor,
            cached_stats,
            dirty: false,
            save_at: None,
        }
    }

    pub fn display_name(&self) -> String {
        match &self.path {
            Some(path) => filename(path),
            None => self.title.clone(),
        }
    }

    fn is_empty_scratch(&self) -> bool {
        self.path.is_none() && self.editor.with_text(str::is_empty)
    }

    fn refresh_stats(&mut self) {
        let rev = self.editor.revision();
        if self.cached_stats.0 != rev {
            self.cached_stats = (rev, self.editor.stats());
        }
    }
}

pub(crate) struct Beryl {
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active_tab: usize,
    pub(crate) hovered_tab: Option<usize>,
    next_tab_id: u64,
    next_scratch_id: u64,
    persist_session: bool,
    /// Held for the process's lifetime so one Beryl owns the session.
    _session_lock: Option<fs::File>,
    /// When a failed session write is retried.
    session_retry_at: Option<Instant>,
    /// Scratch ids of closed or saved tabs; their backups are removed once
    /// a session index that no longer lists them is written.
    discarded_scratch: Vec<u64>,
    /// The error shown for the last failed session write, cleared from the
    /// screen once a later write succeeds.
    session_error: Option<String>,
    /// The warning shown when closing would lose unsaved drafts, with each
    /// tab's text revision at that moment. A second close quits only while
    /// exactly this warning is on screen and no tab's text has changed.
    close_warning: Option<(String, Vec<(u64, u64)>)>,
    pub(crate) line_numbers: bool,
    notes_dir: PathBuf,
    default_note: PathBuf,
    state_path: PathBuf,
    session_dir: PathBuf,
    pub(crate) state: BerylState,
    pub(crate) notes: Vec<NoteEntry>,
    pub(crate) sidebar_open: bool,
    pub(crate) sidebar_scroll: f32,
    pub(crate) filter: TextField,
    pub(crate) find: Option<FindState>,
    pub(crate) overlay: Option<Overlay>,
    pub(crate) focus: FocusTarget,
    pub(crate) error: Option<String>,
    focused: bool,
    pub(crate) drag_over: bool,
    no_animations: bool,
    config: Option<(ConfigStore, ConfigWatcher)>,
}

impl Beryl {
    fn new(explicit_path: Option<PathBuf>) -> io::Result<Self> {
        let paths = Paths {
            notes_dir: notes_dir(),
            default_note: default_note_path(),
            state: state_file_path(),
            session: session_dir_path(),
        };
        Ok(Self::with_paths(explicit_path, paths)?.with_config())
    }

    fn with_paths(explicit_path: Option<PathBuf>, paths: Paths) -> io::Result<Self> {
        let Paths {
            notes_dir,
            default_note,
            state: state_path,
            session: session_dir,
        } = paths;
        let mut session_lock = None;
        let mut startup_error = None;
        let persist_session = explicit_path.is_none()
            && match lock_session(&session_dir) {
                SessionLock::Owned(file) => {
                    session_lock = Some(file);
                    true
                }
                SessionLock::Held => {
                    startup_error = Some(
                        "Another Beryl window keeps the saved session; drafts here are not kept."
                            .to_owned(),
                    );
                    false
                }
                SessionLock::Unavailable => true,
            };
        let mut state = BerylState::load(&state_path);
        let line_numbers = true;
        let mut next_tab_id = 1u64;
        let mut next_scratch_id = 1u64;
        let mut tabs = Vec::new();
        let mut active_tab = 0usize;
        let mut discarded_scratch = Vec::new();

        if let Some(path) = explicit_path {
            let tab = Tab::from_file(next_tab_id, path, line_numbers)?;
            next_tab_id += 1;
            if let Some(dest) = &tab.destination {
                state.record_recent(dest);
            }
            tabs.push(tab);
        } else {
            if persist_session && let Some(id) = highest_scratch_backup(&session_dir) {
                // Start past every backup on disk so new tabs rarely probe.
                next_scratch_id = next_scratch(id);
            }
            if let Some(session) = persist_session
                .then(|| load_session(&session_dir))
                .flatten()
            {
                next_scratch_id = next_scratch_id.max(session.next_scratch_id);
                discarded_scratch = session.discarded;
                for st in session.tabs {
                    if tabs.len() >= MAX_TABS {
                        break;
                    }
                    match st {
                        SessionTab::File(path) => {
                            if fs::metadata(&path).is_ok()
                                && let Ok(tab) = Tab::from_file(next_tab_id, path, line_numbers)
                            {
                                next_tab_id += 1;
                                tabs.push(tab);
                            }
                        }
                        SessionTab::Scratch { id, title } => {
                            let text = load_scratch(&session_dir, id).unwrap_or_default();
                            tabs.push(Tab::scratch(next_tab_id, id, title, text, line_numbers));
                            next_tab_id += 1;
                            next_scratch_id = next_scratch_id.max(id.saturating_add(1));
                        }
                    }
                }
                if !tabs.is_empty() {
                    active_tab = session.active.min(tabs.len() - 1);
                }
            }
            if tabs.is_empty()
                && fs::metadata(&default_note).is_ok()
                && let Ok(tab) = Tab::from_file(next_tab_id, default_note.clone(), line_numbers)
            {
                next_tab_id += 1;
                tabs.push(tab);
            }
            // The loaded index lists none of these, so their backups can
            // go now; any that will not stay queued for the next write.
            discarded_scratch.retain(|&id| {
                !tabs.iter().any(|tab| tab.scratch_id == Some(id))
                    && remove_scratch(&session_dir, id).is_err()
            });
            if tabs.is_empty() {
                let tab = new_scratch(
                    &mut next_scratch_id,
                    &session_dir,
                    persist_session,
                    &tabs,
                    next_tab_id,
                    "new 1".into(),
                    line_numbers,
                );
                tabs.push(tab);
                next_tab_id += 1;
            }
        }

        let notes = scan_tabs_notes(&tabs[active_tab], &notes_dir, &default_note, &state);

        Ok(Self {
            tabs,
            active_tab,
            hovered_tab: None,
            next_tab_id,
            next_scratch_id,
            persist_session,
            _session_lock: session_lock,
            session_retry_at: None,
            discarded_scratch,
            session_error: None,
            close_warning: None,
            line_numbers,
            notes_dir,
            default_note,
            state_path,
            session_dir,
            state,
            notes,
            sidebar_open: false,
            sidebar_scroll: 0.0,
            filter: TextField::new(String::new()),
            find: None,
            overlay: None,
            focus: FocusTarget::Editor,
            error: startup_error,
            focused: false,
            drag_over: false,
            no_animations: std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some(),
            config: None,
        })
    }

    fn with_config(mut self) -> Self {
        self.config = crystal_config::config_path().ok().and_then(|path| {
            let (store, _) = ConfigStore::open_resilient(path).ok()?;
            let watcher = ConfigWatcher::new(store.path()).ok()?;
            Some((store, watcher))
        });
        self
    }

    pub(crate) fn current_tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    fn current_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    fn window_title(&self) -> String {
        format!("{} — Beryl", self.current_tab().display_name())
    }

    fn active_field(&self) -> &TextArea {
        match self.focus {
            FocusTarget::Editor => &self.current_tab().editor,
            FocusTarget::SidebarFilter => &self.filter,
            FocusTarget::FindQuery => self
                .find
                .as_ref()
                .map_or(&self.current_tab().editor, |find| &find.query),
            FocusTarget::FindReplace => self
                .find
                .as_ref()
                .map_or(&self.current_tab().editor, |find| &find.replace),
            FocusTarget::PromptField => match &self.overlay {
                Some(
                    Overlay::Rename(field) | Overlay::SaveAs(field) | Overlay::GoToLine(field),
                ) => field,
                _ => &self.current_tab().editor,
            },
        }
    }

    fn set_focus_target(&mut self, next: FocusTarget, cx: &mut UpdateCx) {
        if self.focus != next {
            self.active_field().set_focus(false);
            self.focus = next;
            cx.cancel_clipboard();
            self.active_field().set_focus(self.focused);
            self.sync_config(cx);
        }
    }

    pub fn is_power_saver(&self) -> bool {
        self.config
            .as_ref()
            .is_some_and(|(store, _)| store.current().quick.power_saver)
    }

    pub fn is_current_pinned(&self) -> bool {
        let tab = self.current_tab();
        tab.destination
            .as_ref()
            .is_some_and(|d| self.state.is_pinned(d))
            || tab.path.as_ref().is_some_and(|p| self.state.is_pinned(p))
    }

    fn sync_config(&self, cx: &mut UpdateCx) {
        let config = self.config.as_ref().map(|(store, _)| store.current());
        if let Some(config) = config {
            cx.apply_accessibility(config);
        }
        let steady = self.no_animations || config.is_some_and(|config| !config.motion_enabled());
        self.active_field().set_steady_caret(steady);
    }

    fn autosave_delay(&self) -> Duration {
        if self.is_power_saver() {
            POWER_SAVER_AUTOSAVE
        } else {
            AUTOSAVE
        }
    }

    fn refresh_notes(&mut self) {
        self.notes = scan_tabs_notes(
            self.current_tab(),
            &self.notes_dir,
            &self.default_note,
            &self.state,
        );
    }

    fn persist_state(&self) {
        let _ = self.state.save(&self.state_path);
    }

    /// Writes changed scratch drafts, then the session index that lists
    /// them. A draft counts as saved only once the index is written too;
    /// until then it stays dirty and is retried after [`SESSION_RETRY`].
    /// Backups of discarded tabs are removed only after an index without
    /// them is on disk.
    fn persist_session_snapshot(&mut self) -> io::Result<()> {
        if !self.persist_session {
            return Ok(());
        }
        // Give placeholder tabs a real slot before anything names them.
        for idx in 0..self.tabs.len() {
            let tab = &self.tabs[idx];
            if tab.destination.is_none()
                && tab.scratch_id.is_some()
                && !tab.reserved
                && let Some(id) =
                    reserve_slot(&mut self.next_scratch_id, &self.session_dir, &self.tabs)
            {
                let tab = &mut self.tabs[idx];
                tab.scratch_id = Some(id);
                tab.reserved = true;
            }
        }
        let mut session_tabs = Vec::with_capacity(self.tabs.len());
        let mut written = Vec::new();
        let mut failure = None;
        for (idx, tab) in self.tabs.iter().enumerate() {
            if let Some(dest) = &tab.destination {
                session_tabs.push(SessionTab::File(dest.clone()));
            } else if let Some(id) = tab.scratch_id {
                if !tab.reserved {
                    failure.get_or_insert_with(|| io::Error::other("no free draft slot"));
                    continue;
                }
                if tab.dirty {
                    match tab
                        .editor
                        .with_text(|text| save_scratch(&self.session_dir, id, text))
                    {
                        Ok(()) => written.push(idx),
                        Err(error) => {
                            failure.get_or_insert(error);
                        }
                    }
                }
                session_tabs.push(SessionTab::Scratch {
                    id,
                    title: tab.title.clone(),
                });
            }
        }
        let data = SessionData {
            tabs: session_tabs,
            active: self.active_tab,
            next_scratch_id: self.next_scratch_id,
            discarded: self.discarded_scratch.clone(),
        };
        match save_session(&self.session_dir, &data) {
            Ok(()) => {
                for idx in written {
                    self.tabs[idx].dirty = false;
                    self.tabs[idx].save_at = None;
                }
                let session_dir = &self.session_dir;
                self.discarded_scratch
                    .retain(|&id| remove_scratch(session_dir, id).is_err());
            }
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
        let Some(error) = failure else {
            if let Some(shown) = self.session_error.take()
                && self.error.as_ref() == Some(&shown)
            {
                self.error = None;
            }
            self.close_warning = None;
            self.session_retry_at = None;
            return Ok(());
        };
        // Retry the whole snapshot, even when every draft is clean and only
        // the index failed.
        self.session_retry_at = Some(Instant::now() + SESSION_RETRY);
        Err(error)
    }

    /// [`Self::persist_session_snapshot`], showing a failure.
    fn persist_session(&mut self) {
        if let Err(error) = self.persist_session_snapshot() {
            self.show_session_error(&error);
        }
    }

    /// Each tab's id and text revision, to tell whether any text changed.
    fn text_revisions(&self) -> Vec<(u64, u64)> {
        self.tabs
            .iter()
            .map(|tab| (tab.id, tab.editor.revision()))
            .collect()
    }

    fn show_session_error(&mut self, error: &io::Error) {
        let message = format!("Could not save unsaved drafts: {error}");
        self.error = Some(message.clone());
        self.session_error = Some(message);
    }

    /// Forgets a scratch tab's backup once the session no longer lists it.
    fn discard_scratch(&mut self, id: u64) {
        if !self.persist_session {
            return;
        }
        if self.discarded_scratch.len() >= MAX_DISCARDED {
            // Writes have failed for this many closes: drop the oldest
            // discarded draft now rather than keep it on disk forever.
            let oldest = self.discarded_scratch.remove(0);
            let _ = remove_scratch(&self.session_dir, oldest);
        }
        self.discarded_scratch.push(id);
    }

    fn next_scratch_title(&self) -> String {
        for n in 1..=999 {
            let candidate = format!("new {n}");
            if !self
                .tabs
                .iter()
                .any(|t| t.path.is_none() && t.title == candidate)
            {
                return candidate;
            }
        }
        format!("new {}", self.next_scratch_id)
    }

    fn new_scratch_tab(&mut self, cx: &mut UpdateCx) -> Redraw {
        if self.tabs.len() >= MAX_TABS {
            self.error = Some(format!("Maximum of {MAX_TABS} open tabs reached."));
            return Redraw::View;
        }
        self.active_field().set_focus(false);
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let title = self.next_scratch_title();
        let tab = new_scratch(
            &mut self.next_scratch_id,
            &self.session_dir,
            self.persist_session,
            &self.tabs,
            id,
            title,
            self.line_numbers,
        );
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.error = None;
        self.focus = FocusTarget::Editor;
        self.active_field().set_focus(self.focused);
        self.sync_config(cx);
        if self.find.is_some() {
            self.recompute_find(false);
        }
        self.persist_session();
        cx.set_title(self.window_title());
        Redraw::View
    }

    fn select_tab(&mut self, index: usize, cx: &mut UpdateCx) -> Redraw {
        if index >= self.tabs.len() || index == self.active_tab {
            return Redraw::None;
        }
        self.active_field().set_focus(false);
        self.active_tab = index;
        self.error = None;
        self.focus = FocusTarget::Editor;
        self.active_field().set_focus(self.focused);
        self.sync_config(cx);
        if self.find.is_some() {
            self.recompute_find(false);
        }
        self.persist_session();
        cx.set_title(self.window_title());
        Redraw::View
    }

    fn open_file_in_tab(&mut self, path: PathBuf, cx: &mut UpdateCx) -> Redraw {
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if let Some(existing) = self.tabs.iter().position(|t| {
            t.destination.as_ref().is_some_and(|d| *d == canonical)
                || t.path.as_ref().is_some_and(|p| *p == path)
        }) {
            return self.select_tab(existing, cx);
        }
        let replace_empty_scratch = self.tabs.len() == 1 && self.tabs[0].is_empty_scratch();
        if !replace_empty_scratch && self.tabs.len() >= MAX_TABS {
            self.error = Some(format!("Maximum of {MAX_TABS} open tabs reached."));
            return Redraw::View;
        }
        let id = self.next_tab_id;
        match Tab::from_file(id, path, self.line_numbers) {
            Ok(tab) => {
                self.next_tab_id += 1;
                self.active_field().set_focus(false);
                if let Some(dest) = &tab.destination {
                    self.state.record_recent(dest);
                    self.persist_state();
                }
                if replace_empty_scratch {
                    if let Some(old_id) = self.tabs[0].scratch_id.filter(|_| self.tabs[0].reserved)
                    {
                        self.discard_scratch(old_id);
                    }
                    self.tabs[0] = tab;
                    self.active_tab = 0;
                } else {
                    self.tabs.push(tab);
                    self.active_tab = self.tabs.len() - 1;
                }
                self.error = None;
                self.focus = FocusTarget::Editor;
                self.active_field().set_focus(self.focused);
                self.sync_config(cx);
                if self.find.is_some() {
                    self.recompute_find(false);
                }
                self.refresh_notes();
                self.persist_session();
                cx.set_title(self.window_title());
                Redraw::View
            }
            Err(error) => {
                self.error = Some(format!("Could not open file: {error}"));
                Redraw::View
            }
        }
    }

    fn close_tab(&mut self, index: usize, save_before_close: bool, cx: &mut UpdateCx) -> Redraw {
        if index >= self.tabs.len() {
            return Redraw::None;
        }
        if save_before_close
            && self.tabs[index].destination.is_some()
            && !self.save_tab(index, false)
        {
            return Redraw::View;
        }
        self.active_field().set_focus(false);
        let removed = self.tabs.remove(index);
        if let Some(scratch_id) = removed.scratch_id.filter(|_| removed.reserved) {
            self.discard_scratch(scratch_id);
        }
        if self.tabs.is_empty() {
            let id = self.next_tab_id;
            self.next_tab_id += 1;
            let tab = new_scratch(
                &mut self.next_scratch_id,
                &self.session_dir,
                self.persist_session,
                &self.tabs,
                id,
                "new 1".into(),
                self.line_numbers,
            );
            self.tabs.push(tab);
            self.active_tab = 0;
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if index < self.active_tab {
            self.active_tab -= 1;
        }
        self.hovered_tab = None;
        self.error = None;
        self.focus = FocusTarget::Editor;
        self.active_field().set_focus(self.focused);
        self.sync_config(cx);
        if self.find.is_some() {
            self.recompute_find(false);
        }
        self.refresh_notes();
        self.persist_session();
        cx.set_title(self.window_title());
        Redraw::View
    }

    fn edited(&mut self, result: EditResult) -> Redraw {
        if result.changed {
            match self.focus {
                FocusTarget::Editor => {
                    let delay = self.autosave_delay();
                    let tab = self.current_tab_mut();
                    tab.dirty = true;
                    tab.save_at = Some(Instant::now() + delay);
                    tab.refresh_stats();
                    if self.find.is_some() {
                        self.recompute_find(false);
                    }
                    self.update_active_preview();
                }
                FocusTarget::FindQuery => {
                    self.recompute_find(true);
                }
                FocusTarget::SidebarFilter => {
                    self.sidebar_scroll = 0.0;
                }
                FocusTarget::FindReplace | FocusTarget::PromptField => {}
            }
        }
        result.redraw()
    }

    fn update_active_preview(&mut self) {
        let tab = self.current_tab();
        let Some(dest) = tab.destination.as_ref() else {
            return;
        };
        let dest = dest.clone();
        let path = tab.path.clone();
        let preview = tab.editor.with_text(library::extract_preview);
        if let Some(entry) = self
            .notes
            .iter_mut()
            .find(|e| e.path == dest || path.as_ref().is_some_and(|p| e.path == *p))
        {
            entry.preview = preview;
        }
    }

    fn save_tab_contents(&mut self, index: usize, explicit: bool) -> bool {
        let Some(tab) = self.tabs.get_mut(index) else {
            return true;
        };
        tab.save_at = None;
        if let Some(dest) = tab.destination.clone() {
            let name = tab.display_name();
            let mut did_save = false;
            if tab.dirty || explicit {
                let status = tab
                    .editor
                    .with_text(|text| write_atomic(&dest, text.as_bytes(), None));
                if let Err(error) = status {
                    self.error = Some(format!("Could not save {name}: {error}"));
                    return false;
                }
                tab.dirty = false;
                self.error = None;
                did_save = true;
            }
            if did_save {
                self.refresh_notes();
            }
            if explicit
                && let Err(error) = crystal_ui::dbus::send_notification(APP_ID, "Note saved", &name)
            {
                self.error = Some(format!("Note saved. Notification unavailable: {error}"));
            }
            return true;
        }
        // Scratch drafts are saved with the session index by `save_tab`.
        true
    }

    /// Saves a tab: a file to its destination, a scratch draft together
    /// with the session index. Returns whether it was saved.
    fn save_tab(&mut self, index: usize, explicit: bool) -> bool {
        let Some(tab) = self.tabs.get(index) else {
            return true;
        };
        if tab.destination.is_some() || tab.scratch_id.is_none() {
            return self.save_tab_contents(index, explicit);
        }
        self.tabs[index].save_at = None;
        let saved = self.persist_session_snapshot();
        if let Err(error) = &saved {
            self.show_session_error(error);
        }
        saved.is_ok()
    }

    /// Saves every file tab, then the scratch drafts and session index.
    fn save_all_tabs(&mut self) -> SaveAll {
        let mut first_error = None;
        for idx in 0..self.tabs.len() {
            if self.tabs[idx].destination.is_some()
                && !self.save_tab_contents(idx, false)
                && first_error.is_none()
            {
                first_error = self.error.clone();
            }
        }
        let drafts = self.persist_session_snapshot();
        if let Some(error) = first_error {
            self.error = Some(error);
            return SaveAll::FileFailed;
        }
        match drafts {
            Ok(()) => SaveAll::Saved,
            Err(error) => {
                self.show_session_error(&error);
                SaveAll::DraftsFailed
            }
        }
    }

    fn open_save_as_prompt(&mut self, cx: &mut UpdateCx) -> Redraw {
        let tab = self.current_tab();
        let suggested = match &tab.path {
            Some(path) => filename(path),
            None => format!("{}.txt", tab.title),
        };
        let field = TextField::new(suggested);
        let len = field.with_text(str::len);
        field.set_selection(0, len);
        self.overlay = Some(Overlay::SaveAs(field));
        self.set_focus_target(FocusTarget::PromptField, cx);
        Redraw::View
    }

    fn open_find(&mut self, show_replace: bool, cx: &mut UpdateCx) -> Redraw {
        let selected = self.current_tab().editor.selected_text();
        let seed = if !selected.is_empty() && !selected.contains('\n') && selected.len() <= 128 {
            selected
        } else {
            String::new()
        };
        if let Some(find) = &mut self.find {
            find.show_replace = find.show_replace || show_replace;
            if !seed.is_empty() {
                find.query = TextField::new(seed);
            }
        } else {
            self.find = Some(FindState::new(seed, show_replace));
        }
        self.recompute_find(true);
        self.set_focus_target(FocusTarget::FindQuery, cx);
        Redraw::View
    }

    fn close_find(&mut self, cx: &mut UpdateCx) -> Redraw {
        if self.find.take().is_none() {
            return Redraw::None;
        }
        self.current_tab().editor.clear_highlights();
        self.set_focus_target(FocusTarget::Editor, cx);
        Redraw::View
    }

    fn recompute_find(&mut self, jump_to_nearest: bool) {
        let editor = self.current_tab().editor.clone();
        let Some(find) = &mut self.find else {
            editor.clear_highlights();
            return;
        };
        let query = find.query.with_text(str::to_owned);
        let matches = editor.find_all(&query, find.case_sensitive);
        let active = if matches.is_empty() {
            None
        } else if jump_to_nearest {
            let caret = editor.selection_range().start;
            let idx = matches.partition_point(|r| r.start < caret);
            Some(if idx < matches.len() { idx } else { 0 })
        } else {
            find.active.map(|i| i.min(matches.len() - 1)).or(Some(0))
        };
        find.matches = matches.clone();
        find.active = active;
        editor.set_highlights(matches, active);
        if jump_to_nearest
            && let Some(idx) = active
            && let Some(range) = find.matches.get(idx).cloned()
        {
            editor.set_selection(range.start, range.end);
        }
    }

    fn step_find(&mut self, forward: bool) -> Redraw {
        let editor = self.current_tab().editor.clone();
        let Some(find) = &mut self.find else {
            return Redraw::None;
        };
        if find.matches.is_empty() {
            return Redraw::None;
        }
        let len = find.matches.len();
        let next = match find.active {
            Some(idx) => {
                if forward {
                    (idx + 1) % len
                } else {
                    (idx + len - 1) % len
                }
            }
            None => 0,
        };
        find.active = Some(next);
        let range = find.matches[next].clone();
        editor.set_highlights(find.matches.clone(), Some(next));
        editor.set_selection(range.start, range.end);
        Redraw::View
    }

    fn replace_current(&mut self) -> Redraw {
        let delay = self.autosave_delay();
        let Some(find) = &self.find else {
            return Redraw::None;
        };
        let Some(idx) = find.active else {
            return Redraw::None;
        };
        let Some(range) = find.matches.get(idx).cloned() else {
            return Redraw::None;
        };
        let replacement = find.replace.with_text(str::to_owned);
        let tab = self.current_tab_mut();
        let res = tab.editor.replace_range(range, &replacement);
        if res.changed {
            tab.dirty = true;
            tab.save_at = Some(Instant::now() + delay);
            tab.refresh_stats();
            self.recompute_find(true);
            self.update_active_preview();
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn replace_all(&mut self) -> Redraw {
        let delay = self.autosave_delay();
        let Some(find) = &self.find else {
            return Redraw::None;
        };
        let query = find.query.with_text(str::to_owned);
        let replacement = find.replace.with_text(str::to_owned);
        let case_sensitive = find.case_sensitive;
        let tab = self.current_tab_mut();
        let (count, res) = tab.editor.replace_all(&query, &replacement, case_sensitive);
        if count > 0 && res.changed {
            tab.dirty = true;
            tab.save_at = Some(Instant::now() + delay);
            tab.refresh_stats();
            self.recompute_find(false);
            self.update_active_preview();
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn confirm_overlay(&mut self, cx: &mut UpdateCx) -> Redraw {
        let Some(overlay) = self.overlay.take() else {
            return Redraw::None;
        };
        match overlay {
            Overlay::Rename(field) => {
                let new_name = field.with_text(str::to_owned);
                let active = self.active_tab;
                if !self.save_tab(active, false) {
                    self.overlay = Some(Overlay::Rename(field));
                    return Redraw::View;
                }
                let Some(old) = self.current_tab().destination.clone() else {
                    return Redraw::View;
                };
                match rename_note(&old, &new_name) {
                    Ok(new_path) => {
                        self.state.replace_path(&old, &new_path);
                        self.persist_state();
                        let tab = self.current_tab_mut();
                        tab.title = filename(&new_path);
                        tab.path = Some(new_path.clone());
                        tab.destination = Some(new_path);
                        self.error = None;
                        self.refresh_notes();
                        self.persist_session();
                        cx.set_title(self.window_title());
                        self.set_focus_target(FocusTarget::Editor, cx);
                        Redraw::View
                    }
                    Err(error) => {
                        self.error = Some(format!("Could not rename file: {error}"));
                        self.overlay = Some(Overlay::Rename(field));
                        Redraw::View
                    }
                }
            }
            Overlay::SaveAs(field) => {
                let raw = field.with_text(|s| s.trim().to_owned());
                if raw.is_empty() {
                    self.overlay = Some(Overlay::SaveAs(field));
                    return Redraw::View;
                }
                let candidate = PathBuf::from(&raw);
                let target = if candidate.is_absolute() {
                    candidate
                } else if let Some(parent) = self
                    .current_tab()
                    .destination
                    .as_deref()
                    .and_then(Path::parent)
                {
                    parent.join(candidate)
                } else {
                    self.notes_dir.join(candidate)
                };
                let status = self
                    .current_tab()
                    .editor
                    .with_text(|text| write_atomic(&target, text.as_bytes(), None));
                match status {
                    Ok(()) => {
                        let resolved = fs::canonicalize(&target).unwrap_or(target.clone());
                        let tab = self.current_tab_mut();
                        let old_scratch = tab.scratch_id.take().filter(|_| tab.reserved);
                        if let Some(old_id) = old_scratch {
                            self.discard_scratch(old_id);
                        }
                        let tab = self.current_tab_mut();
                        tab.title = filename(&target);
                        tab.path = Some(target);
                        tab.destination = Some(resolved.clone());
                        tab.dirty = false;
                        tab.save_at = None;
                        self.error = None;
                        self.state.record_recent(&resolved);
                        self.persist_state();
                        self.refresh_notes();
                        self.persist_session();
                        cx.set_title(self.window_title());
                        self.set_focus_target(FocusTarget::Editor, cx);
                        Redraw::View
                    }
                    Err(error) => {
                        self.error = Some(format!("Could not save file: {error}"));
                        self.overlay = Some(Overlay::SaveAs(field));
                        Redraw::View
                    }
                }
            }
            Overlay::GoToLine(field) => {
                let raw = field.with_text(|s| s.trim().to_owned());
                if let Ok(line) = raw.parse::<usize>()
                    && line >= 1
                {
                    self.current_tab().editor.goto_line(line);
                }
                self.set_focus_target(FocusTarget::Editor, cx);
                Redraw::View
            }
            Overlay::DeleteConfirm => {
                let active = self.active_tab;
                let Some(deleted_dest) = self.tabs[active].destination.clone() else {
                    return self.close_tab(active, false, cx);
                };
                let deleted_path = self.tabs[active].path.clone();
                if let Err(error) = delete_note(&deleted_dest) {
                    self.error = Some(format!("Could not delete file: {error}"));
                    self.set_focus_target(FocusTarget::Editor, cx);
                    return Redraw::View;
                }
                self.state.remove_path(&deleted_dest);
                if let Some(p) = &deleted_path {
                    self.state.remove_path(p);
                }
                self.persist_state();
                self.close_tab(active, false, cx)
            }
            Overlay::Open(_) | Overlay::Info => {
                self.set_focus_target(FocusTarget::Editor, cx);
                Redraw::View
            }
        }
    }

    fn dismiss_overlay(&mut self, cx: &mut UpdateCx) -> Redraw {
        if self.overlay.take().is_none() {
            return Redraw::None;
        }
        self.set_focus_target(FocusTarget::Editor, cx);
        Redraw::View
    }

    fn handle_chooser_event(&mut self, event: FileChooserEvent, cx: &mut UpdateCx) -> Redraw {
        match event {
            FileChooserEvent::Unchanged => Redraw::None,
            FileChooserEvent::Changed => Redraw::View,
            FileChooserEvent::Cancelled => self.dismiss_overlay(cx),
            FileChooserEvent::Picked(path) => {
                self.overlay = None;
                let redraw = self.open_file_in_tab(path, cx);
                if redraw == Redraw::None {
                    Redraw::View
                } else {
                    redraw
                }
            }
        }
    }
}

fn scan_tabs_notes(
    tab: &Tab,
    notes_dir: &Path,
    default_note: &Path,
    state: &BerylState,
) -> Vec<NoteEntry> {
    match &tab.destination {
        Some(dest) => tab
            .editor
            .with_text(|text| scan_notes(notes_dir, default_note, Some((dest, text)), state)),
        None => scan_notes(notes_dir, default_note, None, state),
    }
}

impl App for Beryl {
    type Msg = Message;

    fn view(&self, cx: &mut ViewCx<'_, Message>) -> Node<Message> {
        self.build_view(cx)
    }

    fn on_drag_enter(
        &mut self,
        _: SurfaceId,
        _: crystal_ui::geom::Point,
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
        _: crystal_ui::geom::Point,
        _: u32,
        paths: Vec<PathBuf>,
        cx: &mut UpdateCx,
    ) -> Redraw {
        self.drag_over = false;
        let mut opened = false;
        let mut saw_dir = false;
        for path in paths {
            if fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                saw_dir = true;
                continue;
            }
            self.open_file_in_tab(path, cx);
            opened = true;
        }
        if !opened && saw_dir {
            self.error = Some("Beryl opens files, not folders.".into());
        }
        Redraw::View
    }

    fn update(&mut self, msg: Message, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Message::Noop => Redraw::None,
            Message::EditorPointer(event) => {
                self.set_focus_target(FocusTarget::Editor, cx);
                self.current_tab()
                    .editor
                    .pointer(event, cx.modifiers().shift)
            }
            Message::FilterPointer(event) => {
                self.set_focus_target(FocusTarget::SidebarFilter, cx);
                self.filter.pointer(event, cx.modifiers().shift)
            }
            Message::FindQueryPointer(event) => {
                self.set_focus_target(FocusTarget::FindQuery, cx);
                self.find.as_ref().map_or(Redraw::None, |find| {
                    find.query.pointer(event, cx.modifiers().shift)
                })
            }
            Message::FindReplacePointer(event) => {
                self.set_focus_target(FocusTarget::FindReplace, cx);
                self.find.as_ref().map_or(Redraw::None, |find| {
                    find.replace.pointer(event, cx.modifiers().shift)
                })
            }
            Message::PromptPointer(event) => {
                self.set_focus_target(FocusTarget::PromptField, cx);
                match &self.overlay {
                    Some(
                        Overlay::Rename(field) | Overlay::SaveAs(field) | Overlay::GoToLine(field),
                    ) => field.pointer(event, cx.modifiers().shift),
                    _ => Redraw::None,
                }
            }
            Message::SelectTab(index) => self.select_tab(index, cx),
            Message::CloseTab(index) => self.close_tab(index, true, cx),
            Message::HoverTab(hovered) => {
                if self.hovered_tab == hovered {
                    Redraw::None
                } else {
                    self.hovered_tab = hovered;
                    Redraw::View
                }
            }
            Message::NewTab => {
                if cx.breakpoint().is_some_and(Breakpoint::is_compact) {
                    self.sidebar_open = false;
                }
                self.new_scratch_tab(cx)
            }
            Message::OpenNoteInTab(path) => {
                if cx.breakpoint().is_some_and(Breakpoint::is_compact) {
                    self.sidebar_open = false;
                }
                self.open_file_in_tab(path, cx)
            }
            Message::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
                if self.sidebar_open {
                    self.refresh_notes();
                } else if self.focus == FocusTarget::SidebarFilter {
                    self.set_focus_target(FocusTarget::Editor, cx);
                }
                Redraw::View
            }
            Message::SidebarScroll(offset) => {
                self.sidebar_scroll = offset.max(0.0);
                Redraw::View
            }
            Message::ClearFilter => {
                self.filter = TextField::new(String::new());
                self.sidebar_scroll = 0.0;
                Redraw::View
            }
            Message::RefreshNotes => {
                self.refresh_notes();
                Redraw::View
            }
            Message::OpenChooser => {
                let fallback = if fs::metadata(&self.notes_dir).is_ok() {
                    self.notes_dir.clone()
                } else {
                    home_dir()
                };
                let start = self
                    .current_tab()
                    .destination
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
                    .unwrap_or(fallback);
                let chooser = FileChooser::new("Open file", "Open", FileFilter::ALL, Some(&start));
                self.overlay = Some(Overlay::Open(Box::new(chooser)));
                Redraw::View
            }
            Message::Chooser(chooser_msg) => {
                let Some(Overlay::Open(chooser)) = &mut self.overlay else {
                    return Redraw::None;
                };
                let event = chooser.update(chooser_msg);
                self.handle_chooser_event(event, cx)
            }
            Message::Undo => {
                self.set_focus_target(FocusTarget::Editor, cx);
                let res = self.current_tab().editor.undo();
                self.edited(res)
            }
            Message::Redo => {
                self.set_focus_target(FocusTarget::Editor, cx);
                let res = self.current_tab().editor.redo();
                self.edited(res)
            }
            Message::ToggleLineNumbers => {
                self.line_numbers = !self.line_numbers;
                for tab in &self.tabs {
                    tab.editor.set_line_numbers(self.line_numbers);
                }
                Redraw::View
            }
            Message::TogglePin => {
                let Some(dest) = self.current_tab().destination.clone() else {
                    return Redraw::None;
                };
                self.state.toggle_pin(&dest);
                self.persist_state();
                self.refresh_notes();
                Redraw::View
            }
            Message::ToggleCheckbox => {
                self.set_focus_target(FocusTarget::Editor, cx);
                let res = self.current_tab().editor.toggle_checkbox_on_current_line();
                self.edited(res)
            }
            Message::ToggleFind(replace) => {
                if self.find.is_some() && !replace {
                    self.close_find(cx)
                } else {
                    self.open_find(replace, cx)
                }
            }
            Message::ToggleReplaceRow => {
                if let Some(find) = &mut self.find {
                    find.show_replace = !find.show_replace;
                    if !find.show_replace && self.focus == FocusTarget::FindReplace {
                        self.set_focus_target(FocusTarget::FindQuery, cx);
                    }
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            Message::ToggleFindCase => {
                if let Some(find) = &mut self.find {
                    find.case_sensitive = !find.case_sensitive;
                    self.recompute_find(true);
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            Message::FindNext => self.step_find(true),
            Message::FindPrev => self.step_find(false),
            Message::ReplaceCurrent => self.replace_current(),
            Message::ReplaceAll => self.replace_all(),
            Message::CloseFind => self.close_find(cx),
            Message::StartRename => {
                let Some(path) = self.current_tab().path.as_ref() else {
                    return self.open_save_as_prompt(cx);
                };
                let current = filename(path);
                let field = TextField::new(current);
                let len = field.with_text(str::len);
                field.set_selection(0, len);
                self.overlay = Some(Overlay::Rename(field));
                self.set_focus_target(FocusTarget::PromptField, cx);
                Redraw::View
            }
            Message::StartGoToLine => {
                let (line, _) = self.current_tab().editor.cursor_line_col();
                let field = TextField::new(line.to_string());
                let len = field.with_text(str::len);
                field.set_selection(0, len);
                self.overlay = Some(Overlay::GoToLine(field));
                self.set_focus_target(FocusTarget::PromptField, cx);
                Redraw::View
            }
            Message::StartDelete => {
                if self.current_tab().path.is_none() {
                    return Redraw::None;
                }
                self.overlay = Some(Overlay::DeleteConfirm);
                Redraw::View
            }
            Message::ShowInfo => {
                self.current_tab_mut().refresh_stats();
                self.overlay = Some(Overlay::Info);
                Redraw::View
            }
            Message::FocusPrompt => {
                self.set_focus_target(FocusTarget::PromptField, cx);
                Redraw::View
            }
            Message::ConfirmOverlay => self.confirm_overlay(cx),
            Message::DismissOverlay => self.dismiss_overlay(cx),
            Message::DismissError => {
                self.error = None;
                Redraw::View
            }
            Message::SaveExplicit => {
                if self.current_tab().path.is_none() {
                    return self.open_save_as_prompt(cx);
                }
                let active = self.active_tab;
                self.save_tab(active, true);
                Redraw::View
            }
        }
    }

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.sync_config(cx);
        Redraw::View
    }

    fn on_keyboard_focus(&mut self, focused: bool, _: &mut UpdateCx) -> Redraw {
        self.focused = focused;
        self.active_field().set_focus(focused);
        Redraw::View
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed || key.modifiers.alt || key.modifiers.super_key {
            return None;
        }

        // Route keys to active modal overlay first.
        if let Some(overlay) = &mut self.overlay {
            match overlay {
                Overlay::Open(chooser) => {
                    let event = chooser.key(key);
                    return Some(self.handle_chooser_event(event, cx));
                }
                Overlay::Info => {
                    if key.key == Key::Escape || key.key == Key::Enter {
                        return Some(self.dismiss_overlay(cx));
                    }
                    return Some(Redraw::None);
                }
                Overlay::DeleteConfirm => {
                    return match key.key {
                        Key::Escape => Some(self.dismiss_overlay(cx)),
                        Key::Enter => Some(self.confirm_overlay(cx)),
                        _ => Some(Redraw::None),
                    };
                }
                Overlay::Rename(_) | Overlay::SaveAs(_) | Overlay::GoToLine(_) => {
                    match key.key {
                        Key::Escape => return Some(self.dismiss_overlay(cx)),
                        Key::Enter => return Some(self.confirm_overlay(cx)),
                        _ => {}
                    }
                    let result = self.active_field().key(key, cx);
                    return Some(self.edited(result));
                }
            }
        }

        // Global Notepad++-style shortcuts.
        if key.modifiers.ctrl {
            match key.key {
                Key::Tab => {
                    let len = self.tabs.len();
                    if len > 1 {
                        let next = if key.modifiers.shift {
                            (self.active_tab + len - 1) % len
                        } else {
                            (self.active_tab + 1) % len
                        };
                        return Some(self.select_tab(next, cx));
                    }
                    return Some(Redraw::None);
                }
                _ => match key.code {
                    KEY_N | KEY_T => return Some(self.new_scratch_tab(cx)), // Ctrl+N / Ctrl+T
                    KEY_O => return Some(self.update(Message::OpenChooser, cx)), // Ctrl+O
                    KEY_W => {
                        if self.find.is_some() {
                            return Some(self.close_find(cx));
                        }
                        let active = self.active_tab;
                        return Some(self.close_tab(active, true, cx));
                    } // Ctrl+W
                    KEY_S if key.modifiers.shift => return Some(self.open_save_as_prompt(cx)), // Ctrl+Shift+S
                    KEY_S => return Some(self.update(Message::SaveExplicit, cx)), // Ctrl+S
                    KEY_F => return Some(self.open_find(false, cx)),              // Ctrl+F
                    KEY_H => return Some(self.open_find(true, cx)),               // Ctrl+H
                    KEY_G => return Some(self.update(Message::StartGoToLine, cx)), // Ctrl+G
                    KEY_B => return Some(self.update(Message::ToggleSidebar, cx)), // Ctrl+B
                    KEY_L => return Some(self.update(Message::ToggleCheckbox, cx)), // Ctrl+L
                    KEY_D if key.modifiers.shift => {
                        self.set_focus_target(FocusTarget::Editor, cx);
                        let stamp = format_date(now_unix_secs());
                        let res = self.current_tab().editor.insert_text(&stamp);
                        return Some(self.edited(res));
                    } // Ctrl+Shift+D
                    KEY_D => {
                        self.set_focus_target(FocusTarget::Editor, cx);
                        let res = self.current_tab().editor.duplicate_line_or_selection();
                        return Some(self.edited(res));
                    } // Ctrl+D (Notepad++ duplicate line/selection)
                    _ => {}
                },
            }
        } else {
            match key.key {
                Key::Raw(KEY_F2) => return Some(self.update(Message::StartRename, cx)), // F2
                Key::Raw(KEY_F3) if self.find.is_some() => {
                    return Some(self.step_find(!key.modifiers.shift));
                } // F3 / Shift+F3
                Key::Escape => {
                    if self.find.is_some() {
                        return Some(self.close_find(cx));
                    }
                    if self.focus == FocusTarget::SidebarFilter {
                        self.set_focus_target(FocusTarget::Editor, cx);
                        return Some(Redraw::View);
                    }
                }
                Key::Enter if self.focus == FocusTarget::FindQuery => {
                    return Some(self.step_find(!key.modifiers.shift));
                }
                Key::Enter if self.focus == FocusTarget::FindReplace => {
                    return Some(self.replace_current());
                }
                Key::Tab if self.focus == FocusTarget::FindQuery => {
                    if self.find.as_ref().is_some_and(|f| f.show_replace) {
                        self.set_focus_target(FocusTarget::FindReplace, cx);
                        return Some(Redraw::View);
                    }
                }
                Key::Tab if self.focus == FocusTarget::FindReplace => {
                    self.set_focus_target(FocusTarget::FindQuery, cx);
                    return Some(Redraw::View);
                }
                _ => {}
            }
        }

        // Keep editor/field keys out of framework focus navigation.
        let result = self.active_field().key(key, cx);
        let delay = self.autosave_delay();
        if result.redraw && !result.changed && self.focus == FocusTarget::Editor {
            let tab = self.current_tab_mut();
            if tab.dirty {
                tab.save_at = Some(Instant::now() + delay);
            }
        }
        Some(self.edited(result))
    }

    fn on_clipboard(&mut self, text: String, _: &mut UpdateCx) -> Redraw {
        let result = self.active_field().paste(&text);
        self.edited(result)
    }

    fn sources(&self) -> SourceSet<'_> {
        self.config
            .as_ref()
            .map_or_else(SourceSet::new, |(_, watcher)| {
                SourceSet::single(Source::new(1, watcher.as_fd()))
            })
    }

    fn on_source(&mut self, _: u32, cx: &mut UpdateCx) -> Redraw {
        if let Some((store, watcher)) = &mut self.config
            && watcher.changed().unwrap_or(false)
            && store.reload().unwrap_or(false)
        {
            self.sync_config(cx);
            return Redraw::View;
        }
        Redraw::None
    }

    fn next_deadline(&self) -> Option<Instant> {
        let blink = self.active_field().deadline();
        let save_at = self.tabs.iter().filter_map(|t| t.save_at).min();
        blink
            .into_iter()
            .chain(save_at)
            .chain(self.session_retry_at)
            .min()
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        let mut redraw = self.active_field().tick(now);
        for idx in 0..self.tabs.len() {
            if self.tabs[idx]
                .save_at
                .is_some_and(|deadline| deadline <= now)
            {
                let _ = self.save_tab(idx, false);
                redraw = Redraw::View;
            }
        }
        if self
            .session_retry_at
            .is_some_and(|deadline| deadline <= now)
        {
            self.persist_session();
            redraw = Redraw::View;
        }
        redraw
    }

    fn on_surface_close(&mut self, _: SurfaceId, cx: &mut UpdateCx) {
        // The warning still on screen, with no text changed since, is the
        // user's consent to lose exactly the drafts it was about.
        let revisions = self.text_revisions();
        let warned = self
            .close_warning
            .as_ref()
            .is_some_and(|(message, at)| self.error.as_ref() == Some(message) && *at == revisions);
        match self.save_all_tabs() {
            SaveAll::Saved => cx.quit(),
            SaveAll::DraftsFailed if warned => cx.quit(),
            SaveAll::DraftsFailed => {
                let tracked = self.session_error.is_some() && self.session_error == self.error;
                if let Some(error) = &mut self.error {
                    error.push_str(". Close again to quit without them.");
                    if tracked {
                        // A later successful write clears the warning too.
                        self.session_error = Some(error.clone());
                    }
                }
                self.close_warning = self.error.clone().map(|message| (message, revisions));
                cx.invalidate_surface(SurfaceId::PRIMARY, Redraw::View);
            }
            SaveAll::FileFailed => cx.invalidate_surface(SurfaceId::PRIMARY, Redraw::View),
        }
    }
}

fn main() -> io::Result<()> {
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    let explicit_path = std::env::args_os().nth(1).map(PathBuf::from);
    let app = Beryl::new(explicit_path)?;
    run_with_options(
        SurfaceSpec::toplevel(app.window_title(), APP_ID, (820, 540)),
        RunOptions {
            ui_font_only: true,
            ..RunOptions::default()
        },
        app,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(dir: &Path, explicit_path: Option<PathBuf>) -> Beryl {
        Beryl::with_paths(
            explicit_path,
            Paths {
                notes_dir: dir.join("Notes"),
                default_note: dir.join("notes.txt"),
                state: dir.join("beryl.json"),
                session: dir.join("beryl-session"),
            },
        )
        .unwrap()
    }

    #[test]
    fn notepadpp_scratch_tabs_persist_across_restarts_without_a_file() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-npp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();

        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        // Launch with no files on disk: opens an unsaved "new 1" scratchpad tab.
        {
            let mut app = test_app(&directory, None);
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.current_tab().display_name(), "new 1");
            assert!(app.current_tab().path.is_none());

            // Type directly into scratch tab 1 without creating any user file.
            let edit = app.current_tab().editor.paste("draft one");
            app.edited(edit);

            // Open a second scratch tab "new 2" and type into it.
            app.update(Message::NewTab, &mut cx);
            assert_eq!(app.tabs.len(), 2);
            assert_eq!(app.current_tab().display_name(), "new 2");
            let edit = app.current_tab().editor.paste("draft two");
            app.edited(edit);

            // Snapshot session on close.
            assert_eq!(app.save_all_tabs(), SaveAll::Saved);
        }

        // Relaunch: both unsaved scratch tabs and active tab index are restored!
        {
            let mut app = test_app(&directory, None);
            assert_eq!(app.tabs.len(), 2);
            assert_eq!(app.active_tab, 1);
            assert_eq!(app.tabs[0].editor.with_text(str::to_owned), "draft one");
            assert_eq!(app.tabs[1].editor.with_text(str::to_owned), "draft two");

            // Ctrl+S on a scratch tab opens Save As prompt and converts it to a real file.
            app.update(Message::SaveExplicit, &mut cx);
            assert!(matches!(app.overlay, Some(Overlay::SaveAs(_))));
            if let Some(Overlay::SaveAs(ref mut field)) = app.overlay {
                *field = TextField::new("saved.txt".into());
            }
            app.update(Message::ConfirmOverlay, &mut cx);
            let saved_path = app.current_tab().destination.clone().unwrap();
            assert_eq!(fs::read_to_string(&saved_path).unwrap(), "draft two");

            // Deleting the saved file removes it from disk and closes its tab.
            app.update(Message::StartDelete, &mut cx);
            app.update(Message::ConfirmOverlay, &mut cx);
            assert!(!saved_path.exists());
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.current_tab().display_name(), "new 1");

            // Closing the last tab creates a fresh empty "new 1" buffer.
            app.update(Message::CloseTab(0), &mut cx);
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.current_tab().display_name(), "new 1");
            assert!(app.current_tab().editor.with_text(str::is_empty));
        }

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn new_scratch_tabs_never_reuse_or_delete_an_existing_backup() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-ids-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let session = directory.join("beryl-session");
        fs::create_dir_all(&session).unwrap();
        // A draft left by a session whose index is gone.
        fs::write(library::scratch_backup_path(&session, 1), "old draft").unwrap();

        let mut app = test_app(&directory, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_ne!(app.current_tab().scratch_id, Some(1));
        assert!(app.current_tab().editor.with_text(str::is_empty));
        // A second process leaves the session to the first.
        let other = test_app(&directory, None);
        assert!(!other.persist_session);
        assert!(other.error.is_some());
        drop(other);
        app.update(Message::NewTab, &mut cx);
        assert!(app.tabs.iter().all(|tab| tab.scratch_id != Some(1)));
        assert_eq!(
            fs::read_to_string(library::scratch_backup_path(&session, 1)).unwrap(),
            "old draft"
        );

        // A closed draft's backup goes once the index no longer lists it.
        let edit = app.current_tab().editor.paste("closing");
        app.edited(edit);
        assert_eq!(app.save_all_tabs(), SaveAll::Saved);
        let closed = app.current_tab().scratch_id.unwrap();
        let backup = library::scratch_backup_path(&session, closed);
        assert!(backup.exists());
        let active = app.active_tab;
        app.update(Message::CloseTab(active), &mut cx);
        assert!(!backup.exists());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn leftover_backups_never_receive_a_new_tab() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-orphans-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let session = directory.join("beryl-session");
        fs::create_dir_all(&session).unwrap();
        // More orphans than the allocator probes, and no index.
        for id in 1..=(MAX_SCRATCH_PROBES as u64 + 1) {
            fs::write(library::scratch_backup_path(&session, id), "orphan").unwrap();
        }
        let mut app = test_app(&directory, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.update(Message::NewTab, &mut cx);
        assert!(app.tabs.iter().all(|tab| tab.reserved));
        assert_eq!(app.save_all_tabs(), SaveAll::Saved);
        for id in 1..=(MAX_SCRATCH_PROBES as u64 + 1) {
            assert!(app.tabs.iter().all(|tab| tab.scratch_id != Some(id)));
            let text = fs::read_to_string(library::scratch_backup_path(&session, id)).unwrap();
            assert_eq!(text, "orphan");
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn discarded_backups_are_removed_on_the_next_launch() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-discard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let session = directory.join("beryl-session");
        fs::create_dir_all(&session).unwrap();
        // Beryl stopped after publishing an index without slot 7, before
        // removing its backup.
        fs::write(library::scratch_backup_path(&session, 7), "closed").unwrap();
        fs::write(library::scratch_backup_path(&session, 8), "kept").unwrap();
        let data = SessionData {
            tabs: vec![SessionTab::Scratch {
                id: 8,
                title: "new 1".into(),
            }],
            active: 0,
            next_scratch_id: 9,
            discarded: vec![7, 8],
        };
        save_session(&session, &data).unwrap();

        let app = test_app(&directory, None);
        assert!(!library::scratch_backup_path(&session, 7).exists());
        assert!(app.current_tab().editor.with_text(|text| text == "kept"));
        assert!(app.discarded_scratch.is_empty());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn scratch_ids_wrap_instead_of_spinning_at_the_counter_limit() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-wrap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let session = directory.join("beryl-session");
        fs::create_dir_all(&session).unwrap();
        let data = SessionData {
            tabs: vec![SessionTab::Scratch {
                id: u64::MAX,
                title: "new 1".into(),
            }],
            active: 0,
            next_scratch_id: u64::MAX,
            discarded: Vec::new(),
        };
        save_session(&session, &data).unwrap();

        let mut app = test_app(&directory, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.update(Message::NewTab, &mut cx);
        assert_eq!(app.current_tab().scratch_id, Some(1));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_failed_session_write_keeps_drafts_dirty_and_asks_before_closing() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let mut app = test_app(&directory, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        let edit = app.current_tab().editor.paste("draft");
        app.edited(edit);
        // The session directory cannot be created.
        let session = directory.join("beryl-session");
        let _ = fs::remove_dir_all(&session);
        fs::write(&session, b"not a directory").unwrap();

        assert_eq!(app.save_all_tabs(), SaveAll::DraftsFailed);
        assert!(app.current_tab().dirty);
        assert!(app.session_retry_at.is_some(), "a retry is pending");
        assert!(app.error.is_some());

        let quits = |app: &mut Beryl| {
            let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
            app.on_surface_close(SurfaceId::PRIMARY, &mut cx);
            format!("{cx:?}").contains("quit: true")
        };
        assert!(!quits(&mut app), "the first close only warns");
        assert!(app.close_warning.is_some());

        // Text typed after the warning is not covered by it.
        let edit = app.current_tab().editor.paste("more");
        app.edited(edit);
        assert!(!quits(&mut app), "new text warns again");
        // Dismissing the warning withdraws it.
        app.error = None;
        assert!(!quits(&mut app), "a dismissed warning warns again");
        assert!(quits(&mut app), "closing again over the warning quits");
        app.update(Message::NewTab, &mut cx);

        // Once writing works again the drafts are saved and the error clears.
        fs::remove_file(&session).unwrap();
        assert_eq!(app.save_all_tabs(), SaveAll::Saved);
        assert!(app.tabs.iter().all(|tab| !tab.dirty));
        assert!(app.close_warning.is_none());
        assert!(app.session_retry_at.is_none());
        assert!(app.error.is_none());

        // An index-only failure, with every draft clean, is retried too.
        fs::rename(&session, directory.join("moved")).unwrap();
        fs::write(&session, b"not a directory").unwrap();
        app.persist_session();
        let retry = app.session_retry_at.expect("index retry scheduled");
        assert_eq!(app.next_deadline(), Some(retry));
        fs::remove_file(&session).unwrap();
        fs::rename(directory.join("moved"), &session).unwrap();
        app.on_deadline(retry, &mut cx);
        assert!(app.session_retry_at.is_none());
        assert!(app.error.is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn editing_replaces_the_autosave_deadline_and_saves_the_latest_text() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-autosave-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("note.txt");
        fs::write(&path, "one").unwrap();
        let mut app = test_app(&directory, Some(path.clone()));
        let edit = app.current_tab().editor.paste("a");
        app.edited(edit);
        let first = app.current_tab().save_at.unwrap();
        let edit = app.current_tab().editor.paste("b");
        app.edited(edit);
        let latest = app.current_tab().save_at.unwrap();
        assert!(latest >= first);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.on_deadline(latest - Duration::from_nanos(1), &mut cx);
        assert_eq!(fs::read_to_string(&path).unwrap(), "one");
        app.on_deadline(latest, &mut cx);
        assert_eq!(fs::read_to_string(&path).unwrap(), "abone");
        assert_eq!(app.next_deadline(), None);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn multi_tab_find_replace_goto_rename_and_delete() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-workflow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let initial = directory.join("notes.txt");
        fs::write(&initial, "buy milk\nbuy bread").unwrap();

        let mut app = test_app(&directory, Some(initial.clone()));
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        // Go to line 2 and toggle checkbox.
        app.update(Message::StartGoToLine, &mut cx);
        if let Some(Overlay::GoToLine(ref mut field)) = app.overlay {
            *field = TextField::new("2".into());
        }
        app.update(Message::ConfirmOverlay, &mut cx);
        assert_eq!(app.current_tab().editor.cursor_line_col(), (2, 1));
        app.update(Message::ToggleCheckbox, &mut cx);
        assert!(
            app.current_tab()
                .editor
                .with_text(|t| t.contains("- [ ] buy bread"))
        );

        // Find and replace all.
        app.open_find(true, &mut cx);
        let find = app.find.as_mut().unwrap();
        find.query = TextField::new("buy".into());
        find.replace = TextField::new("get".into());
        app.recompute_find(true);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 2);
        app.update(Message::ReplaceAll, &mut cx);
        assert!(
            app.current_tab()
                .editor
                .with_text(|t| t.contains("get milk") && t.contains("- [ ] get bread"))
        );

        // Rename file.
        app.update(Message::StartRename, &mut cx);
        if let Some(Overlay::Rename(ref mut field)) = app.overlay {
            *field = TextField::new("Groceries".into());
        }
        app.update(Message::ConfirmOverlay, &mut cx);
        assert_eq!(app.current_tab().display_name(), "Groceries.txt");

        // Delete file -> falls back cleanly to a fresh "new 1" scratch tab.
        let deleted = app.current_tab().destination.clone().unwrap();
        app.update(Message::StartDelete, &mut cx);
        app.update(Message::ConfirmOverlay, &mut cx);
        assert!(!deleted.exists());
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.current_tab().display_name(), "new 1");
        assert!(app.current_tab().path.is_none());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn dropping_files_opens_tabs_and_rejects_directories() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-dnd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let subdir = directory.join("folder");
        fs::create_dir_all(&subdir).unwrap();
        let dropped = directory.join("dropped.md");
        fs::write(&dropped, "hello from lattice").unwrap();

        let mut app = test_app(&directory, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        app.on_drag_enter(
            SurfaceId::PRIMARY,
            crystal_ui::geom::Point::new(100.0, 100.0),
            &[crystal_ui::dnd::MIME_URI_LIST.to_owned()],
            crystal_ui::dnd::action::COPY | crystal_ui::dnd::action::MOVE,
            &mut cx,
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

        app.on_drop(
            SurfaceId::PRIMARY,
            crystal_ui::geom::Point::new(100.0, 100.0),
            crystal_ui::dnd::action::COPY,
            vec![subdir.clone(), dropped.clone()],
            &mut cx,
        );
        assert!(!app.drag_over);
        assert_eq!(app.current_tab().display_name(), "dropped.md");
        assert!(
            app.current_tab()
                .editor
                .with_text(|t| t == "hello from lattice")
        );

        fs::remove_dir_all(directory).unwrap();
    }
}
