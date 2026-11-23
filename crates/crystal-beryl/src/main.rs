mod library;
mod view;

use crystal_config::{ConfigStore, ConfigWatcher};
use crystal_sys::{fd::AsFd, fs};
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    EditResult, EditorPointer, FileChooser, FileChooserEvent, FileChooserMsg, FileFilter, TextArea,
    TextField, TextStats,
};
use crystal_ui::{App, Redraw, RunOptions, Source, SourceSet, UpdateCx, ViewCx, run_with_options};
use library::{
    BerylState, NoteEntry, default_note_path, delete_note, filename, format_date,
    next_untitled_path, notes_dir, now_unix_secs, open_note, rename_note, save_note, scan_notes,
    state_file_path,
};
use std::cell::Cell;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const APP_ID: &str = "crystal.beryl";
const AUTOSAVE: Duration = Duration::from_secs(1);
/// Longer autosave debounce in Power saver to reduce SSD writes and fsyncs.
const POWER_SAVER_AUTOSAVE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Editor,
    SidebarFilter,
    FindQuery,
    FindReplace,
    PromptField,
}

#[derive(Clone)]
pub enum Message {
    Noop,
    EditorPointer(EditorPointer),
    FilterPointer(EditorPointer),
    FindQueryPointer(EditorPointer),
    FindReplacePointer(EditorPointer),
    PromptPointer(EditorPointer),
    ToggleSidebar,
    SidebarScroll(f32),
    ClearFilter,
    RefreshNotes,
    SelectNote(PathBuf),
    NewNote,
    OpenChooser,
    Chooser(FileChooserMsg),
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
    StartSaveAs,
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

pub struct FindState {
    pub query: TextField,
    pub replace: TextField,
    pub show_replace: bool,
    pub case_sensitive: bool,
    pub matches: Vec<Range<usize>>,
    pub active: Option<usize>,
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

pub enum Overlay {
    Open(Box<FileChooser>),
    Rename(TextField),
    SaveAs(TextField),
    DeleteConfirm,
    Info,
}

pub struct Beryl {
    pub path: PathBuf,
    pub destination: PathBuf,
    pub editor: TextArea,
    pub cached_stats: (u64, TextStats),
    pub notes_dir: PathBuf,
    pub default_note: PathBuf,
    pub state_path: PathBuf,
    pub state: BerylState,
    pub notes: Vec<NoteEntry>,
    pub sidebar_open: bool,
    pub compact: Cell<bool>,
    pub sidebar_scroll: f32,
    pub filter: TextField,
    pub find: Option<FindState>,
    pub overlay: Option<Overlay>,
    pub focus: FocusTarget,
    pub error: Option<String>,
    pub dirty: bool,
    pub save_at: Option<Instant>,
    pub focused: bool,
    pub no_animations: bool,
    pub config: Option<(ConfigStore, ConfigWatcher)>,
}

impl Beryl {
    fn new(path: PathBuf, sidebar_open: bool) -> io::Result<Self> {
        let (destination, editor) = open_note(&path)?;
        let notes_dir = notes_dir();
        let default_note = default_note_path();
        let state_path = state_file_path();
        let mut state = BerylState::load(&state_path);
        state.record_recent(&destination);
        let stats = (editor.revision(), editor.stats());
        let notes = editor
            .with_text(|text| scan_notes(&notes_dir, &default_note, &destination, text, &state));
        let config = crystal_config::config_path().ok().and_then(|path| {
            let (store, _) = ConfigStore::open_resilient(path).ok()?;
            let watcher = ConfigWatcher::new(store.path()).ok()?;
            Some((store, watcher))
        });
        Ok(Self {
            path,
            destination,
            editor,
            cached_stats: stats,
            notes_dir,
            default_note,
            state_path,
            state,
            notes,
            sidebar_open,
            compact: Cell::new(false),
            sidebar_scroll: 0.0,
            filter: TextField::new(String::new()),
            find: None,
            overlay: None,
            focus: FocusTarget::Editor,
            error: None,
            dirty: false,
            save_at: None,
            focused: false,
            no_animations: std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some(),
            config,
        })
    }

    fn active_field(&self) -> &TextArea {
        match self.focus {
            FocusTarget::Editor => &self.editor,
            FocusTarget::SidebarFilter => &self.filter,
            FocusTarget::FindQuery => self.find.as_ref().map_or(&self.editor, |find| &find.query),
            FocusTarget::FindReplace => self
                .find
                .as_ref()
                .map_or(&self.editor, |find| &find.replace),
            FocusTarget::PromptField => match &self.overlay {
                Some(Overlay::Rename(field) | Overlay::SaveAs(field)) => field,
                _ => &self.editor,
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
        self.state.is_pinned(&self.destination) || self.state.is_pinned(&self.path)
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

    fn refresh_stats(&mut self) {
        let rev = self.editor.revision();
        if self.cached_stats.0 != rev {
            self.cached_stats = (rev, self.editor.stats());
        }
    }

    fn refresh_notes(&mut self) {
        self.notes = self.editor.with_text(|text| {
            scan_notes(
                &self.notes_dir,
                &self.default_note,
                &self.destination,
                text,
                &self.state,
            )
        });
    }

    fn persist_state(&self) {
        let _ = self.state.save(&self.state_path);
    }

    fn edited(&mut self, result: EditResult) -> Redraw {
        if result.changed {
            match self.focus {
                FocusTarget::Editor => {
                    self.dirty = true;
                    self.save_at = Some(Instant::now() + self.autosave_delay());
                    self.refresh_stats();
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
        let preview = self.editor.with_text(library::extract_preview);
        if let Some(entry) = self
            .notes
            .iter_mut()
            .find(|e| e.path == self.destination || e.path == self.path)
        {
            entry.preview = preview;
        }
    }

    fn save(&mut self, explicit: bool) -> bool {
        self.save_at = None;
        if self.dirty || explicit {
            let status = self
                .editor
                .with_text(|text| save_note(&self.destination, text));
            if let Err(error) = status {
                self.error = Some(format!("Could not save {}: {error}", filename(&self.path)));
                return false;
            }
            self.dirty = false;
            self.error = None;
            self.refresh_notes();
        }
        if explicit
            && let Err(error) =
                crystal_ui::dbus::send_notification(APP_ID, "Note saved", &filename(&self.path))
        {
            self.error = Some(format!("Note saved. Notification unavailable: {error}"));
        }
        true
    }

    fn switch_to_note(&mut self, path: PathBuf, cx: &mut UpdateCx) -> Redraw {
        if path == self.destination || path == self.path {
            return Redraw::None;
        }
        if !self.save(false) {
            return Redraw::View;
        }
        match open_note(&path) {
            Ok((destination, editor)) => {
                self.active_field().set_focus(false);
                self.path = path;
                self.destination = destination.clone();
                self.editor = editor;
                self.dirty = false;
                self.save_at = None;
                self.error = None;
                self.cached_stats = (self.editor.revision(), self.editor.stats());
                self.state.record_recent(&destination);
                self.persist_state();
                self.refresh_notes();
                if self.find.is_some() {
                    self.recompute_find(false);
                }
                self.focus = FocusTarget::Editor;
                self.active_field().set_focus(self.focused);
                self.sync_config(cx);
                cx.set_title(title(&self.path));
                Redraw::View
            }
            Err(error) => {
                self.error = Some(format!("Could not open note: {error}"));
                Redraw::View
            }
        }
    }

    fn create_new_note(&mut self, cx: &mut UpdateCx) -> Redraw {
        if !self.save(false) {
            return Redraw::View;
        }
        if let Err(error) = fs::create_dir_all(&self.notes_dir) {
            self.error = Some(format!("Could not create Notes folder: {error}"));
            return Redraw::View;
        }
        let path = next_untitled_path(&self.notes_dir);
        if let Err(error) = save_note(&path, "") {
            self.error = Some(format!("Could not create note: {error}"));
            return Redraw::View;
        }
        self.switch_to_note(path, cx)
    }

    fn open_find(&mut self, show_replace: bool, cx: &mut UpdateCx) -> Redraw {
        let selected = self.editor.selected_text();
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
        self.editor.clear_highlights();
        self.set_focus_target(FocusTarget::Editor, cx);
        Redraw::View
    }

    fn recompute_find(&mut self, jump_to_nearest: bool) {
        let Some(find) = &mut self.find else {
            self.editor.clear_highlights();
            return;
        };
        let query = find.query.with_text(str::to_owned);
        let matches = self.editor.find_all(&query, find.case_sensitive);
        let active = if matches.is_empty() {
            None
        } else if jump_to_nearest {
            let caret = self.editor.selection_range().start;
            let idx = matches.partition_point(|r| r.start < caret);
            Some(if idx < matches.len() { idx } else { 0 })
        } else {
            find.active.map(|i| i.min(matches.len() - 1)).or(Some(0))
        };
        find.matches = matches.clone();
        find.active = active;
        self.editor.set_highlights(matches, active);
        if jump_to_nearest
            && let Some(idx) = active
            && let Some(range) = find.matches.get(idx).cloned()
        {
            self.editor.set_selection(range.start, range.end);
        }
    }

    fn step_find(&mut self, forward: bool) -> Redraw {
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
        self.editor.set_highlights(find.matches.clone(), Some(next));
        self.editor.set_selection(range.start, range.end);
        Redraw::View
    }

    fn replace_current(&mut self) -> Redraw {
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
        let res = self.editor.replace_range(range, &replacement);
        if res.changed {
            self.dirty = true;
            self.save_at = Some(Instant::now() + self.autosave_delay());
            self.refresh_stats();
            self.recompute_find(true);
            self.update_active_preview();
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn replace_all(&mut self) -> Redraw {
        let Some(find) = &self.find else {
            return Redraw::None;
        };
        let query = find.query.with_text(str::to_owned);
        let replacement = find.replace.with_text(str::to_owned);
        let case_sensitive = find.case_sensitive;
        let (count, res) = self
            .editor
            .replace_all(&query, &replacement, case_sensitive);
        if count > 0 && res.changed {
            self.dirty = true;
            self.save_at = Some(Instant::now() + self.autosave_delay());
            self.refresh_stats();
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
                if !self.save(false) {
                    self.overlay = Some(Overlay::Rename(field));
                    return Redraw::View;
                }
                match rename_note(&self.destination, &new_name) {
                    Ok(new_path) => {
                        let old = self.destination.clone();
                        self.state.replace_path(&old, &new_path);
                        self.persist_state();
                        self.path = new_path.clone();
                        self.destination = new_path;
                        self.error = None;
                        self.refresh_notes();
                        cx.set_title(title(&self.path));
                        self.set_focus_target(FocusTarget::Editor, cx);
                        Redraw::View
                    }
                    Err(error) => {
                        self.error = Some(format!("Could not rename note: {error}"));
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
                } else {
                    self.destination
                        .parent()
                        .unwrap_or(Path::new("."))
                        .join(candidate)
                };
                let status = self.editor.with_text(|text| save_note(&target, text));
                match status {
                    Ok(()) => {
                        let resolved = fs::canonicalize(&target).unwrap_or(target.clone());
                        self.path = target;
                        self.destination = resolved.clone();
                        self.dirty = false;
                        self.save_at = None;
                        self.error = None;
                        self.state.record_recent(&resolved);
                        self.persist_state();
                        self.refresh_notes();
                        cx.set_title(title(&self.path));
                        self.set_focus_target(FocusTarget::Editor, cx);
                        Redraw::View
                    }
                    Err(error) => {
                        self.error = Some(format!("Could not save copy: {error}"));
                        self.overlay = Some(Overlay::SaveAs(field));
                        Redraw::View
                    }
                }
            }
            Overlay::DeleteConfirm => {
                let deleted = self.destination.clone();
                if let Err(error) = delete_note(&deleted) {
                    self.error = Some(format!("Could not delete note: {error}"));
                    self.set_focus_target(FocusTarget::Editor, cx);
                    return Redraw::View;
                }
                self.dirty = false;
                self.save_at = None;
                self.state.remove_path(&deleted);
                self.persist_state();
                let next_path = self
                    .notes
                    .iter()
                    .find(|n| n.path != deleted)
                    .map(|n| n.path.clone())
                    .unwrap_or_else(|| self.default_note.clone());
                self.switch_to_note(next_path, cx)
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
                self.switch_to_note(path, cx)
            }
        }
    }
}

impl App for Beryl {
    type Msg = Message;

    fn view(&self, cx: &mut ViewCx<'_, Message>) -> Node<Message> {
        self.build_view(cx)
    }

    fn update(&mut self, msg: Message, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Message::Noop => Redraw::None,
            Message::EditorPointer(event) => {
                self.set_focus_target(FocusTarget::Editor, cx);
                self.editor.pointer(event, cx.modifiers().shift)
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
                    Some(Overlay::Rename(field) | Overlay::SaveAs(field)) => {
                        field.pointer(event, cx.modifiers().shift)
                    }
                    _ => Redraw::None,
                }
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
            Message::SelectNote(path) => {
                if self.compact.get() {
                    self.sidebar_open = false;
                }
                self.switch_to_note(path, cx)
            }
            Message::NewNote => {
                if self.compact.get() {
                    self.sidebar_open = false;
                }
                self.create_new_note(cx)
            }
            Message::OpenChooser => {
                let start = self.destination.parent().unwrap_or(Path::new("."));
                let chooser = FileChooser::new("Open note", "Open", FileFilter::ALL, Some(start));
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
            Message::TogglePin => {
                self.state.toggle_pin(&self.destination);
                self.persist_state();
                self.refresh_notes();
                Redraw::View
            }
            Message::ToggleCheckbox => {
                self.set_focus_target(FocusTarget::Editor, cx);
                let result = self.editor.toggle_checkbox_on_current_line();
                self.edited(result)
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
                let current = filename(&self.path);
                let field = TextField::new(current);
                let len = field.with_text(str::len);
                field.set_selection(0, len);
                self.overlay = Some(Overlay::Rename(field));
                self.set_focus_target(FocusTarget::PromptField, cx);
                Redraw::View
            }
            Message::StartSaveAs => {
                let current = filename(&self.path);
                let field = TextField::new(current);
                let len = field.with_text(str::len);
                field.set_selection(0, len);
                self.overlay = Some(Overlay::SaveAs(field));
                self.set_focus_target(FocusTarget::PromptField, cx);
                Redraw::View
            }
            Message::StartDelete => {
                self.overlay = Some(Overlay::DeleteConfirm);
                Redraw::View
            }
            Message::ShowInfo => {
                self.refresh_stats();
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
                self.save(true);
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
                Overlay::Rename(_) | Overlay::SaveAs(_) => {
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

        // Global shortcuts.
        if key.modifiers.ctrl {
            match key.code {
                49 => return Some(self.create_new_note(cx)), // Ctrl+N
                24 => return Some(self.update(Message::OpenChooser, cx)), // Ctrl+O
                31 if key.modifiers.shift => return Some(self.update(Message::StartSaveAs, cx)), // Ctrl+Shift+S
                31 => {
                    self.save(true);
                    return Some(Redraw::View);
                } // Ctrl+S
                33 => return Some(self.open_find(false, cx)), // Ctrl+F
                35 => return Some(self.open_find(true, cx)),  // Ctrl+H
                48 => return Some(self.update(Message::ToggleSidebar, cx)), // Ctrl+B
                38 => return Some(self.update(Message::ToggleCheckbox, cx)), // Ctrl+L
                32 if key.modifiers.shift => {
                    self.set_focus_target(FocusTarget::Editor, cx);
                    let stamp = format_date(now_unix_secs());
                    let res = self.editor.insert_text(&stamp);
                    return Some(self.edited(res));
                } // Ctrl+Shift+D
                _ => {}
            }
        } else {
            match key.key {
                Key::Raw(60) => return Some(self.update(Message::StartRename, cx)), // F2
                Key::Raw(61) if self.find.is_some() => {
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
        if result.redraw && !result.changed && self.dirty && self.focus == FocusTarget::Editor {
            self.save_at = Some(Instant::now() + self.autosave_delay());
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
        self.active_field()
            .deadline()
            .into_iter()
            .chain(self.save_at)
            .min()
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        let redraw = self.active_field().tick(now);
        if self.save_at.is_some_and(|deadline| deadline <= now) {
            let had_error = self.error.is_some();
            let saved = self.save(false);
            if !saved || had_error {
                return Redraw::View;
            }
            return Redraw::View;
        }
        redraw
    }

    fn on_surface_close(&mut self, _: SurfaceId, cx: &mut UpdateCx) {
        if self.save(false) {
            cx.quit();
        } else {
            cx.invalidate_surface(SurfaceId::PRIMARY, Redraw::View);
        }
    }
}

fn title(path: &Path) -> String {
    format!("{} — Beryl", filename(path))
}

fn main() -> io::Result<()> {
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    let explicit_arg = std::env::args_os().nth(1);
    let sidebar_open = explicit_arg.is_none();
    let path = explicit_arg.map_or_else(default_note_path, PathBuf::from);
    let app = Beryl::new(path, sidebar_open)?;
    run_with_options(
        SurfaceSpec::toplevel(title(&app.path), APP_ID, (780, 520)),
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

    fn test_app(dir: &Path, path: PathBuf) -> Beryl {
        let (destination, editor) = open_note(&path).unwrap();
        let stats = (editor.revision(), editor.stats());
        let notes_dir = dir.join("Notes");
        let default_note = dir.join("notes.txt");
        let state_path = dir.join("beryl.json");
        let state = BerylState::default();
        let notes =
            editor.with_text(|t| scan_notes(&notes_dir, &default_note, &destination, t, &state));
        Beryl {
            path,
            destination,
            editor,
            cached_stats: stats,
            notes_dir,
            default_note,
            state_path,
            state,
            notes,
            sidebar_open: true,
            compact: Cell::new(false),
            sidebar_scroll: 0.0,
            filter: TextField::new(String::new()),
            find: None,
            overlay: None,
            focus: FocusTarget::Editor,
            error: None,
            dirty: false,
            save_at: None,
            focused: false,
            no_animations: false,
            config: None,
        }
    }

    #[test]
    fn editing_replaces_the_autosave_deadline_and_saves_the_latest_text() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-autosave-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("note.txt");
        fs::write(&path, "one").unwrap();
        let mut app = test_app(&directory, path.clone());
        let edit = app.editor.paste("a");
        app.edited(edit);
        let first = app.save_at.unwrap();
        let edit = app.editor.paste("b");
        app.edited(edit);
        let latest = app.save_at.unwrap();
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
    fn create_pin_rename_find_replace_and_delete_notes() {
        let directory =
            std::env::temp_dir().join(format!("crystal-beryl-workflow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let initial = directory.join("notes.txt");
        fs::write(&initial, "Initial note").unwrap();

        let mut app = test_app(&directory, initial.clone());
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        // Create a new note in ~/Notes.
        app.update(Message::NewNote, &mut cx);
        assert_eq!(filename(&app.path), "Untitled.md");
        assert!(app.notes.len() >= 2);

        // Edit and toggle checkbox.
        let edit = app.editor.paste("buy milk\nbuy bread");
        app.edited(edit);
        app.update(Message::ToggleCheckbox, &mut cx);
        assert!(app.editor.with_text(|t| t.contains("- [ ] buy bread")));

        // Pin the new note and verify it sorts first.
        app.update(Message::TogglePin, &mut cx);
        assert!(app.is_current_pinned());
        assert_eq!(app.notes[0].path, app.destination);

        // Find and replace all.
        app.open_find(true, &mut cx);
        let find = app.find.as_mut().unwrap();
        find.query = TextField::new("buy".into());
        find.replace = TextField::new("get".into());
        app.recompute_find(true);
        assert_eq!(app.find.as_ref().unwrap().matches.len(), 2);
        app.update(Message::ReplaceAll, &mut cx);
        assert!(
            app.editor
                .with_text(|t| t.contains("get milk") && t.contains("- [ ] get bread"))
        );

        // Rename note.
        app.update(Message::StartRename, &mut cx);
        if let Some(Overlay::Rename(ref mut field)) = app.overlay {
            *field = TextField::new("Groceries".into());
        }
        app.update(Message::ConfirmOverlay, &mut cx);
        assert_eq!(filename(&app.path), "Groceries.md");
        assert!(app.is_current_pinned());

        // Delete note and confirm fallback to remaining note.
        let deleted = app.destination.clone();
        app.update(Message::StartDelete, &mut cx);
        app.update(Message::ConfirmOverlay, &mut cx);
        assert!(!deleted.exists());
        assert_eq!(filename(&app.path), "notes.txt");

        fs::remove_dir_all(directory).unwrap();
    }
}
