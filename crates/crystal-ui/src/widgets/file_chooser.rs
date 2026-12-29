//! A modal file chooser over a window, in the manner of the GNOME and KDE
//! open dialogs: Places, a breadcrumb, the folder's subfolders and matching
//! files, and a preview of the selected image.
//!
//! The host owns a [`FileChooser`], stacks [`FileChooser::view`] over its
//! window, and routes [`FileChooserMsg`]s (through `From`) and keys back.
//! Folders are read once when entered and never watched, so an open chooser
//! makes no wakeups. Only one preview is held at a time.
//!
//! Folders are read and previews decoded on short-lived worker threads, so
//! a hung network mount cannot freeze the app. The chooser waits briefly
//! ([`GRACE`]) for the result so local folders show at once; a slower one
//! arrives later: the host polls [`FileChooser::source`] and calls
//! [`FileChooser::poll`] when it is ready.

use crate::event::{Breakpoint, Key, KeyEvent};
use crate::format::{basename, format_bytes, natural_cmp};
use crate::geom::{Constraints, Insets, Radii, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::layout::{Align, Column, Justify, PanelBox, PressStyle, Row, Scroll, Stack};
use crate::text::{TextEngine, TextStyle};
use crate::theme::{ColorToken, Theme, WidgetGlass};
use crate::thumbs::{DECODED_PIXELS, ThumbBudget, Thumbs};
use crate::tree::{Node, WidgetState};
use crate::widgets::menu::header;
use crate::widgets::overlays::{placed, scrim};
use crate::widgets::{
    Breadcrumb, Button, CustomDiff, CustomWidget, Icon, IconButton, Label, empty_state,
};
use crystal_renderer::Canvas;
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use std::cell::Cell;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Folders with more entries show only the first ones, sorted.
pub const MAX_ENTRIES: usize = 4096;
/// How long the UI waits for a folder or preview before showing that it
/// is still reading. Local folders take far less.
#[cfg(not(test))]
const GRACE: Option<Duration> = Some(Duration::from_millis(150));
/// Tests wait for every result, so they never race the worker.
#[cfg(test)]
const GRACE: Option<Duration> = None;
/// Worker threads that may be left blocked (a hung mount) across every
/// chooser; past this, new reads are refused until one returns.
const MAX_WORKERS: usize = 8;
static WORKERS: AtomicUsize = AtomicUsize::new(0);
const ROW_HEIGHT: f32 = 36.0;
/// The preview is decoded at twice its logical size so it stays sharp on
/// 2× outputs; one preview is at most 440×280 pixels (480 KiB).
const PREVIEW_WIDTH: f32 = 220.0;
const PREVIEW_HEIGHT: f32 = 140.0;
/// Maximum number of decoded row thumbnails held by an open [`FileChooser`].
pub const THUMB_MAX_ENTRIES: usize = 32;
/// Hard decoded RGBA byte cap for an open [`FileChooser`]'s thumbnail cache (1 MiB).
pub const THUMB_MAX_BYTES: usize = 1024 * 1024;

/// The files a chooser offers, such as `PNG images` with `["png"]`.
/// Extensions are matched without case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileFilter {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
}

impl FileFilter {
    pub const ALL: Self = Self {
        name: "All files",
        extensions: &[],
    };

    pub const PNG: Self = Self {
        name: "PNG images",
        extensions: &["png"],
    };

    /// The pictures a wallpaper can be: PNG, JPEG, and BMP.
    pub const WALLPAPER: Self = Self {
        name: "Images",
        extensions: crystal_config::WALLPAPER_EXTENSIONS,
    };

    pub fn matches(&self, path: &Path) -> bool {
        self.extensions.is_empty()
            || path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| self.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
    }

    /// Every extension is a picture the chooser previews (and refuses
    /// to pick when it does not decode).
    fn is_image(&self) -> bool {
        !self.extensions.is_empty()
            && self.extensions.iter().all(|e| {
                crystal_config::WALLPAPER_EXTENSIONS
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(e))
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FileChooserMsg {
    /// Enter a folder (a place or a breadcrumb segment).
    Go(PathBuf),
    /// Click on entry `index`: a folder opens, a file is selected.
    Click(usize),
    /// Double-click on entry `index`: a file is chosen.
    Activate(usize),
    Scroll(f32),
    Confirm,
    Cancel,
    /// A click inside the card that hit nothing else.
    Inside,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FileChooserEvent {
    /// Nothing visible changed.
    Unchanged,
    /// The chooser changed; rebuild the view.
    Changed,
    /// The user chose this file; close the chooser.
    Picked(PathBuf),
    /// The user dismissed the chooser.
    Cancelled,
}

#[derive(Clone, Debug)]
struct Entry {
    name: String,
    directory: bool,
    size: u64,
}

impl Entry {
    /// Folders first, then by name without case.
    fn order(&self, other: &Self) -> std::cmp::Ordering {
        other
            .directory
            .cmp(&self.directory)
            .then_with(|| natural_cmp(&self.name, &other.name))
    }
}

/// [`Entry`] in list order, for the bounded heap in [`read_folder`].
struct Ranked(Entry);

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Ranked {}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.order(&other.0)
    }
}

/// A folder as read: its first [`MAX_ENTRIES`] entries in list order, and
/// how many matched in all.
struct Listing {
    entries: Vec<Entry>,
    total: usize,
}

/// A folder read on a worker, and what to do with it.
struct FolderJob {
    dir: PathBuf,
    /// The entry to select once it is shown.
    select: Option<String>,
    /// Open the home folder instead when this one cannot be read.
    fall_back_home: bool,
    result: Job<io::Result<Listing>>,
}

/// A preview decoded on a worker, for entry `index` of the folder shown.
struct PreviewJob {
    index: usize,
    result: Job<io::Result<Arc<Thumbnail>>>,
}

/// The result slot of one worker thread.
struct Job<T>(Arc<Mutex<Option<T>>>);

impl<T: Send + 'static> Job<T> {
    /// Runs `work` on a new thread, which fills the slot and wakes
    /// `waker`. Dropping the job abandons the result. Without a waker the
    /// work runs here and now.
    fn spawn(
        waker: Option<&Arc<Waker>>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<Self> {
        let Some(waker) = waker else {
            return Ok(Self(Arc::new(Mutex::new(Some(work())))));
        };
        if WORKERS.fetch_add(1, Ordering::AcqRel) >= MAX_WORKERS {
            WORKERS.fetch_sub(1, Ordering::AcqRel);
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "still waiting for earlier reads",
            ));
        }
        let slot = Arc::new(Mutex::new(None));
        let (slot_bg, waker) = (Arc::clone(&slot), Arc::clone(waker));
        let spawned = std::thread::Builder::new()
            .name("file-chooser".into())
            .spawn(move || {
                let value = work();
                WORKERS.fetch_sub(1, Ordering::AcqRel);
                if let Ok(mut slot) = slot_bg.lock() {
                    *slot = Some(value);
                }
                waker.wake();
            });
        if let Err(error) = spawned {
            WORKERS.fetch_sub(1, Ordering::AcqRel);
            return Err(error);
        }
        Ok(Self(slot))
    }

    fn take(&self) -> Option<T> {
        self.0.lock().ok()?.take()
    }
}

pub struct FileChooser {
    title: String,
    accept: String,
    filter: FileFilter,
    home: PathBuf,
    places: Vec<(String, IconName, PathBuf)>,
    dir: PathBuf,
    entries: Vec<Entry>,
    /// Matching entries in the folder, when more than [`MAX_ENTRIES`].
    truncated: Option<usize>,
    show_hidden: bool,
    selected: Option<usize>,
    preview: Option<Arc<Thumbnail>>,
    /// Bounded freedesktop thumbnail cache for visible rows and fallback previews.
    thumbs: Thumbs,
    /// Wakes the host when a worker finishes (`None` if no eventfd could
    /// be made: then reads run on the caller's thread).
    waker: Option<Arc<Waker>>,
    folder_job: Option<FolderJob>,
    preview_job: Option<PreviewJob>,
    error: Option<String>,
    offset: f32,
    /// The list's visible height from the last view, for keyboard reveal.
    visible: Cell<f32>,
    /// Whether the accept button is enabled, when the owner decides it
    /// (a save dialog's typed name, a folder picker); else a picked file.
    ready: Option<bool>,
    /// Type-ahead letters typed so far, and when the last one came.
    typed: String,
    typed_at: Option<Instant>,
}

/// A pause this long starts a new type-ahead search.
const TYPEAHEAD_RESET: Duration = Duration::from_secs(1);
/// Longest type-ahead prefix kept; no file name needs more to be found.
const TYPEAHEAD_MAX: usize = 64;

impl std::fmt::Debug for FileChooser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileChooser")
            .field("title", &self.title)
            .field("dir", &self.dir)
            .field("entries", &self.entries.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl FileChooser {
    /// Opens in `start` (or its parent when it is a file), falling back to
    /// the home directory. A file `start` that matches is selected.
    pub fn new(
        title: impl Into<String>,
        accept: impl Into<String>,
        filter: FileFilter,
        start: Option<&Path>,
    ) -> Self {
        let home = crystal_sys::dirs::home()
            .and_then(|home| crystal_sys::fs::canonicalize(home).ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let mut places = vec![("Home".to_owned(), IconName::House, home.clone())];
        places.extend(
            crate::userdirs::load(&home)
                .into_iter()
                .map(|(dir, path)| (basename(&path), dir.glyph(), path)),
        );
        places.push(("Computer".into(), IconName::HardDrive, PathBuf::from("/")));
        let waker = Waker::new().ok().map(Arc::new);
        let thumb_budget = ThumbBudget::new(THUMB_MAX_ENTRIES, THUMB_MAX_BYTES, DECODED_PIXELS);
        let thumbs = match &waker {
            Some(waker) => Thumbs::with_budget(thumb_budget).with_waker(Arc::clone(waker)),
            None => Thumbs::with_budget(thumb_budget),
        };
        let mut chooser = Self {
            title: title.into(),
            accept: accept.into(),
            filter,
            home: home.clone(),
            places,
            dir: home.clone(),
            entries: Vec::new(),
            truncated: None,
            show_hidden: false,
            selected: None,
            preview: None,
            thumbs,
            waker,
            folder_job: None,
            preview_job: None,
            error: None,
            offset: 0.0,
            ready: None,
            typed: String::new(),
            typed_at: None,
            visible: Cell::new(0.0),
        };
        let start = start.and_then(|path| crystal_sys::fs::canonicalize(path).ok());
        let (dir, file) = match start {
            Some(path) if path.is_dir() => (path, None),
            Some(path) => (
                path.parent()
                    .map_or_else(|| home.clone(), Path::to_path_buf),
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned()),
            ),
            None => (home.clone(), None),
        };
        chooser.read(dir, file, true);
        chooser
    }

    /// The descriptor to poll while a folder, preview, or thumbnail is being
    /// read elsewhere; call [`Self::poll`] when it is readable.
    pub fn source(&self) -> Option<BorrowedFd<'_>> {
        let waker = self.waker.as_ref()?;
        (self.folder_job.is_some() || self.preview_job.is_some() || self.thumbs.is_working())
            .then(|| waker.as_fd())
    }

    /// Shows what the workers finished.
    pub fn poll(&mut self) -> FileChooserEvent {
        if let Some(waker) = &self.waker {
            let _ = waker.drain();
        }
        let mut changed = false;
        if let Some(job) = &self.folder_job
            && let Some(result) = job.result.take()
        {
            let job = self.folder_job.take().expect("checked above");
            self.show_folder(job, result);
            changed = true;
        }
        if let Some(job) = &self.preview_job
            && let Some(result) = job.result.take()
        {
            let index = job.index;
            self.preview_job = None;
            if self.selected == Some(index) {
                match result {
                    Ok(thumbnail) => self.preview = Some(thumbnail),
                    Err(error) => self.error = Some(format!("Cannot read this image: {error}")),
                }
            }
            changed = true;
        }
        if self.thumbs.ready() {
            changed = true;
        }
        if changed {
            FileChooserEvent::Changed
        } else {
            FileChooserEvent::Unchanged
        }
    }

    /// Waits for the folder and preview workers, for at most `timeout`
    /// (`None`: until they finish), and shows what they read. Background
    /// thumbnail generation is never awaited synchronously.
    fn wait(&mut self, timeout: Option<Duration>) {
        let Some(waker) = self.waker.clone() else {
            // The work already ran inline.
            self.poll();
            return;
        };
        while self.folder_job.is_some() || self.preview_job.is_some() {
            let mut fds = [crystal_sys::poll::PollFd::readable(waker.as_fd())];
            if !matches!(crystal_sys::poll::wait(&mut fds, timeout), Ok(ready) if ready > 0) {
                return;
            }
            self.poll();
        }
    }

    /// Waits until every folder and preview asked for has been read, as
    /// goldens and other scripted runs need.
    pub fn settle(&mut self) {
        self.wait(None);
    }

    /// Whether a folder is still being read.
    pub fn reading(&self) -> bool {
        self.folder_job.is_some()
    }

    /// The folder being shown.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The selected file, if any (never a folder).
    /// Lets the owner enable the accept button without a selected file
    /// (`Some`), as a save dialog does once it has a name, or restores the
    /// default (`None`: enabled while a file is selected).
    pub fn set_ready(&mut self, ready: Option<bool>) {
        self.ready = ready;
    }

    /// Whether the accept button is enabled.
    pub fn accept_ready(&self) -> bool {
        self.ready.unwrap_or_else(|| {
            self.selection().is_some() && (!self.filter.is_image() || self.preview.is_some())
        })
    }

    pub fn selection(&self) -> Option<PathBuf> {
        let entry = &self.entries[self.selected?];
        (!entry.directory).then(|| self.dir.join(&entry.name))
    }

    /// The selected image's preview, when the filter is for images.
    pub fn preview(&self) -> Option<&Arc<Thumbnail>> {
        self.preview.as_ref()
    }

    /// Starts reading `dir`; it shows once read, with `select` selected.
    /// On failure the chooser stays where it was (or, with
    /// `fall_back_home`, opens the home folder).
    fn enter(&mut self, dir: PathBuf) {
        self.read(dir, None, false);
    }

    fn read(&mut self, dir: PathBuf, select: Option<String>, fall_back_home: bool) {
        let (filter, hidden, target) = (self.filter, self.show_hidden, dir.clone());
        match Job::spawn(self.waker.as_ref(), move || {
            read_folder(&target, filter, hidden)
        }) {
            Ok(result) => {
                self.folder_job = Some(FolderJob {
                    dir,
                    select,
                    fall_back_home,
                    result,
                });
                self.wait(GRACE);
            }
            Err(error) => self.error = Some(format!("Cannot open {}: {error}", basename(&dir))),
        }
    }

    fn show_folder(&mut self, job: FolderJob, result: io::Result<Listing>) {
        let listing = match result {
            Ok(listing) => listing,
            Err(error) => {
                self.error = Some(format!("Cannot open {}: {error}", basename(&job.dir)));
                if job.fall_back_home && job.dir != self.home {
                    self.read(self.home.clone(), None, false);
                }
                return;
            }
        };
        self.dir = job.dir;
        self.truncated = (listing.total > listing.entries.len()).then_some(listing.total);
        self.entries = listing.entries;
        self.selected = None;
        self.preview = None;
        self.preview_job = None;
        self.error = None;
        self.offset = 0.0;
        if let Some(name) = job.select
            && let Some(index) = self.entries.iter().position(|e| e.name == name)
        {
            self.select(index);
            self.reveal(index);
        }
        self.queue_thumbnails(true);
    }

    /// Updates the bounded thumbnail window for the currently visible rows.
    fn queue_thumbnails(&mut self, changed: bool) {
        let height = self.visible.get();
        let height = if height > 0.0 {
            height
        } else {
            12.0 * ROW_HEIGHT
        };
        let (_, first, last) = self.rows(height);
        let dir = &self.dir;
        self.thumbs.show(
            dir,
            &self.entries,
            |entry| {
                if entry.directory {
                    std::borrow::Cow::Borrowed(Path::new(""))
                } else {
                    std::borrow::Cow::Owned(dir.join(&entry.name))
                }
            },
            first..last,
            changed,
        );
    }

    fn select(&mut self, index: usize) {
        if self.selected == Some(index) {
            return;
        }
        self.selected = Some(index);
        self.preview = None;
        self.preview_job = None;
        self.error = None;
        if let Some(path) = self.selection().filter(|_| self.filter.is_image()) {
            let work = move || {
                Thumbnail::load_picture(
                    &path,
                    (PREVIEW_WIDTH * 2.0) as u32,
                    (PREVIEW_HEIGHT * 2.0) as u32,
                )
            };
            match Job::spawn(self.waker.as_ref(), work) {
                Ok(result) => {
                    self.preview_job = Some(PreviewJob { index, result });
                    self.wait(GRACE);
                }
                Err(error) => self.error = Some(format!("Cannot read this image: {error}")),
            }
        }
    }

    fn reveal(&mut self, index: usize) {
        let top = index as f32 * ROW_HEIGHT;
        let visible = self.visible.get().max(ROW_HEIGHT);
        let next = self.offset.max(top + ROW_HEIGHT - visible).min(top);
        if next != self.offset {
            self.offset = next;
            self.queue_thumbnails(false);
        }
    }

    fn activate(&mut self, index: usize) -> FileChooserEvent {
        let Some(entry) = self.entries.get(index) else {
            return FileChooserEvent::Unchanged;
        };
        if entry.directory {
            let dir = self.dir.join(&entry.name);
            self.enter(dir);
            FileChooserEvent::Changed
        } else {
            self.select(index);
            self.confirm()
        }
    }

    fn confirm(&mut self) -> FileChooserEvent {
        match self.selected {
            Some(index) if self.entries[index].directory => self.activate(index),
            Some(_) => match self.selection() {
                // A picture that cannot be decoded would not work as a wallpaper.
                Some(_) if self.filter.is_image() && self.preview.is_none() => {
                    FileChooserEvent::Unchanged
                }
                Some(path) => FileChooserEvent::Picked(path),
                None => FileChooserEvent::Unchanged,
            },
            None => FileChooserEvent::Unchanged,
        }
    }

    pub fn update(&mut self, msg: FileChooserMsg) -> FileChooserEvent {
        match msg {
            FileChooserMsg::Go(dir) => self.enter(dir),
            FileChooserMsg::Click(index) => match self.entries.get(index) {
                Some(entry) if entry.directory => return self.activate(index),
                Some(_) => self.select(index),
                None => return FileChooserEvent::Unchanged,
            },
            FileChooserMsg::Activate(index) => return self.activate(index),
            FileChooserMsg::Scroll(offset) => {
                // Only the visible rows are built: rebuild when that range
                // changes, so rows scrolled into view exist.
                let height = self.visible.get();
                let (_, first, last) = self.rows(height);
                self.offset = offset;
                let (_, now_first, now_last) = self.rows(height);
                if (now_first, now_last) == (first, last) {
                    return FileChooserEvent::Unchanged;
                }
                self.queue_thumbnails(false);
            }
            FileChooserMsg::Confirm => return self.confirm(),
            FileChooserMsg::Cancel => return FileChooserEvent::Cancelled,
            FileChooserMsg::Inside => return FileChooserEvent::Unchanged,
        }
        FileChooserEvent::Changed
    }

    /// Handles a key press. Every key is taken while the chooser is open.
    pub fn key(&mut self, key: &KeyEvent) -> FileChooserEvent {
        if !key.pressed {
            return FileChooserEvent::Unchanged;
        }
        let last = self.entries.len().checked_sub(1);
        let page = (self.visible.get() / ROW_HEIGHT).floor().max(1.0) as usize;
        if key.text.is_none_or(char::is_control) {
            self.typed.clear();
        }
        let target = match key.key {
            Key::Escape => return FileChooserEvent::Cancelled,
            Key::Enter => return self.confirm(),
            Key::Backspace => return self.up(),
            Key::Up if key.modifiers.alt => return self.up(),
            Key::Down if key.modifiers.alt => return self.confirm(),
            Key::Up => self.selected.map_or(last, |i| Some(i.saturating_sub(1))),
            Key::Down => self
                .selected
                .map_or(Some(0), |i| Some((i + 1).min(last.unwrap_or(0)))),
            Key::PageUp => self.selected.map(|i| i.saturating_sub(page)),
            Key::PageDown => self
                .selected
                .map_or(Some(0), |i| Some((i + page).min(last.unwrap_or(0)))),
            Key::Home => Some(0),
            Key::End => last,
            _ if key.modifiers.ctrl && key.is_shortcut('h') => {
                self.show_hidden = !self.show_hidden;
                let selected = self.selection().as_deref().map(basename);
                self.read(self.dir.clone(), selected, false);
                return FileChooserEvent::Changed;
            }
            _ => match key.text.filter(|c| !c.is_control()) {
                Some(typed) => self.typeahead(typed, Instant::now()),
                None => return FileChooserEvent::Unchanged,
            },
        };
        match target {
            Some(index) if index < self.entries.len() => {
                if self.selected == Some(index) {
                    return FileChooserEvent::Unchanged;
                }
                self.select(index);
                self.reveal(index);
                FileChooserEvent::Changed
            }
            _ => FileChooserEvent::Unchanged,
        }
    }

    /// Type-ahead: letters typed in quick succession find the first entry
    /// whose name starts with all of them, from the selection on. The same
    /// letter repeated steps through the entries starting with it.
    fn typeahead(&mut self, typed: char, now: Instant) -> Option<usize> {
        if self
            .typed_at
            .is_none_or(|at| now.saturating_duration_since(at) > TYPEAHEAD_RESET)
        {
            self.typed.clear();
        }
        self.typed_at = Some(now);
        if self.typed.chars().count() < TYPEAHEAD_MAX {
            self.typed.extend(typed.to_lowercase());
        }
        let mut letters = self.typed.chars();
        let first = letters.next()?;
        let repeated = letters.all(|c| c == first);
        let (prefix, start) = if repeated {
            (first.to_string(), self.selected.map_or(0, |i| i + 1))
        } else {
            (self.typed.clone(), self.selected.unwrap_or(0))
        };
        let starts = |e: &Entry| e.name.to_lowercase().starts_with(&prefix);
        (start..self.entries.len())
            .chain(0..start.min(self.entries.len()))
            .find(|&i| starts(&self.entries[i]))
    }

    fn up(&mut self) -> FileChooserEvent {
        let Some(parent) = self.dir.parent().map(Path::to_path_buf) else {
            return FileChooserEvent::Unchanged;
        };
        let child = basename(&self.dir);
        self.read(parent, Some(child), false);
        FileChooserEvent::Changed
    }

    fn place_name(&self, path: &Path) -> String {
        if path == self.home {
            "Home".into()
        } else if path == Path::new("/") {
            "Computer".into()
        } else {
            basename(path)
        }
    }

    fn crumbs<M: From<FileChooserMsg>>(&self, compact: bool) -> Node<M> {
        // The deepest folders, with long names shortened, so the current one
        // stays in view; "…" opens the folder above them.
        let shown = if compact { 2 } else { 4 };
        let mut segments = Vec::new();
        for path in self.dir.ancestors() {
            let name = if segments.len() == shown && path != self.home {
                "…".into()
            } else {
                let name = self.place_name(path);
                match name.char_indices().nth(24) {
                    Some((end, _)) => format!("{}…", &name[..end]),
                    None => name,
                }
            };
            segments.push((name, M::from(FileChooserMsg::Go(path.into()))));
            if path == self.home || segments.len() > shown {
                break;
            }
        }
        segments.reverse();
        Breadcrumb::build(segments)
    }

    fn places<M: From<FileChooserMsg>>(&self, compact: bool) -> Node<M> {
        let rows = self
            .places
            .iter()
            .map(|(name, glyph, path)| {
                let selected = *path == self.dir;
                let color = if selected {
                    ColorToken::OnAccent
                } else {
                    ColorToken::Text
                };
                Node::panel_box(
                    PanelBox::new(
                        Row::new(vec![
                            Node::icon(Icon::sized(*glyph, 14.0, color)),
                            Node::label(Label::new(name).with_color(color).ellipsis(true)),
                        ])
                        .with_gap(8.0)
                        .with_align(Align::Center)
                        .node(),
                    )
                    .with_padding(Insets::xy(8.0, 0.0))
                    .with_radii(Radii::uniform(8.0))
                    .pressable(if selected {
                        PressStyle::Accent
                    } else {
                        PressStyle::Hover
                    }),
                )
                .height_px(32.0 * crate::text::control_scale())
                .on_click(M::from(FileChooserMsg::Go(path.clone())))
            })
            .map(|row| if compact { row } else { row.fill_width() })
            .collect::<Vec<_>>();
        if compact {
            Node::scroll(Scroll::horizontal(
                Row::new(rows)
                    .with_gap(4.0)
                    .with_align(Align::Center)
                    .node(),
            ))
            .fill_width()
            .height_px(36.0 * crate::text::control_scale())
        } else {
            Node::scroll(Scroll::vertical(Column::new(rows).with_gap(2.0).node()))
                .width_px(150.0 * crate::text::control_scale())
                .fill_height()
        }
    }

    fn row<M: From<FileChooserMsg>>(&self, index: usize) -> Node<M> {
        let entry = &self.entries[index];
        let glyph = if entry.directory {
            IconName::Folder
        } else if self.filter.is_image() {
            IconName::Image
        } else {
            IconName::File
        };
        let color = if entry.directory {
            ColorToken::Accent
        } else {
            ColorToken::Text2
        };
        let detail = if entry.directory {
            "Folder".to_owned()
        } else {
            format_bytes(entry.size)
        };
        let leading = if !entry.directory
            && let Some(thumbnail) = self.thumbs.get(&self.dir.join(&entry.name))
        {
            thumbnail.node(4.0).width_px(24.0).height_px(24.0)
        } else {
            Node::stack(
                Stack::new(vec![Node::icon(Icon::sized(glyph, 16.0, color))])
                    .with_align(Align::Center, Align::Center),
            )
            .width_px(24.0)
            .height_px(24.0)
        };
        let mut node = Node::panel_box(
            PanelBox::new(
                Row::new(vec![
                    leading,
                    Node::label(Label::new(&entry.name).ellipsis(true)).grow(1.0),
                    Node::label(
                        Label::new(detail)
                            .secondary()
                            .with_style(TextStyle::caption()),
                    ),
                ])
                .with_gap(10.0)
                .with_align(Align::Center)
                .node(),
            )
            .with_padding(Insets::xy(10.0, 0.0))
            .with_radii(Radii::uniform(8.0))
            .pressable(PressStyle::Selection)
            .selected(self.selected == Some(index)),
        )
        .key(format!("chooser-{index}-{}", entry.name))
        .fill_width()
        .height_px(ROW_HEIGHT - 2.0)
        .on_click(M::from(FileChooserMsg::Click(index)));
        if !entry.directory {
            node = node.on_double_click(M::from(FileChooserMsg::Activate(index)));
        }
        Node::column(vec![node]).fill_width().height_px(ROW_HEIGHT)
    }

    /// The clamped scroll offset and the range of rows built for a list
    /// `height` high, with one spare row either side.
    fn rows(&self, height: f32) -> (f32, usize, usize) {
        let count = self.entries.len();
        let offset = self
            .offset
            .clamp(0.0, (count as f32 * ROW_HEIGHT - height).max(0.0));
        let first = ((offset / ROW_HEIGHT).floor() as usize)
            .saturating_sub(1)
            .min(count);
        let last = (((offset + height) / ROW_HEIGHT).ceil() as usize + 1).min(count);
        (offset, first, last)
    }

    fn list<M: From<FileChooserMsg>>(&self, height: f32) -> Node<M> {
        self.visible.set(height);
        if self.entries.is_empty() {
            let text = if self.reading() {
                "Reading this folder…"
            } else if self.error.is_some() {
                "This folder cannot be read"
            } else {
                "No folders or matching files"
            };
            return Column::new(vec![empty_state(IconName::Folder, text)])
                .with_align(Align::Center)
                .with_justify(Justify::Center)
                .node()
                .key("chooser-empty")
                .fill_width()
                .fill_height();
        }
        // Only the visible rows are built, as in Lattice.
        let count = self.entries.len();
        let (offset, first, last) = self.rows(height);
        let rows = (first..last).map(|i| self.row(i)).collect();
        let space = |rows: usize| Node::column(vec![]).height_px(rows as f32 * ROW_HEIGHT);
        Node::scroll(
            Scroll::vertical(
                Node::column(vec![
                    space(first),
                    Node::column(rows).fill_width(),
                    space(count - last),
                ])
                .fill_width(),
            )
            .with_offset(offset),
        )
        .key(format!("chooser-list-{}", self.dir.display()))
        .on_scroll_position(|y| M::from(FileChooserMsg::Scroll(y)))
        .fill_width()
        .fill_height()
    }

    fn preview_pane<M>(&self) -> Node<M> {
        let cached = self.selection().and_then(|path| self.thumbs.get(&path));
        let picture = match self.preview.as_ref().or(cached) {
            Some(thumbnail) => thumbnail.node(10.0),
            None => Node::stack(
                Stack::new(vec![Node::icon(Icon::sized(
                    if self.filter.is_image() {
                        IconName::Image
                    } else {
                        IconName::File
                    },
                    36.0,
                    ColorToken::Text3,
                ))])
                .with_align(Align::Center, Align::Center),
            ),
        };
        let picture = Node::panel_box(
            PanelBox::new(picture.fill_width().fill_height())
                .with_background(ColorToken::WindowPanel)
                .with_border(ColorToken::Edge)
                .with_radii(Radii::uniform(10.0)),
        )
        .width_px(PREVIEW_WIDTH)
        .height_px(PREVIEW_HEIGHT);
        let mut children = vec![picture];
        match self.selected.map(|i| &self.entries[i]) {
            Some(entry) if !entry.directory => {
                children.push(Node::label(
                    Label::new(&entry.name)
                        .with_style(TextStyle::label())
                        .wrap(Some(3)),
                ));
                let mut detail = format_bytes(entry.size);
                if let Some(t) = &self.preview {
                    detail = format!("{} × {} · {detail}", t.source_width, t.source_height);
                }
                children.push(Node::label(
                    Label::new(detail)
                        .secondary()
                        .with_style(TextStyle::caption()),
                ));
            }
            _ => children.push(Node::label(
                Label::new(format!(
                    "Select a file to preview it. {}.",
                    self.filter.name
                ))
                .secondary()
                .with_style(TextStyle::caption())
                .wrap(Some(3)),
            )),
        }
        Column::new(children)
            .with_gap(8.0)
            .node()
            .width_px(PREVIEW_WIDTH)
    }

    fn footer<M: Clone + From<FileChooserMsg>>(&self, compact: bool) -> Node<M> {
        let status = if let Some(error) = &self.error {
            Label::new(error).with_color(ColorToken::Error)
        } else if compact && let Some(path) = self.selection() {
            Label::new(basename(&path))
        } else if let Some(folder) = self
            .folder_job
            .as_ref()
            .filter(|_| !self.entries.is_empty())
        {
            Label::new(format!("Reading {}…", basename(&folder.dir))).secondary()
        } else if let Some(total) = self.truncated {
            Label::new(format!("Showing the first {MAX_ENTRIES} of {total} items")).secondary()
        } else {
            Label::new(self.filter.name).secondary()
        };
        let ready = self.accept_ready();
        Row::new(vec![
            Node::label(status.ellipsis(true).with_style(TextStyle::caption())).grow(1.0),
            Node::button(Button::new("Cancel").on_click(M::from(FileChooserMsg::Cancel))),
            Node::button(
                Button::new(self.accept.as_str())
                    .primary()
                    .disabled(!ready)
                    .on_click(M::from(FileChooserMsg::Confirm)),
            ),
        ])
        .with_gap(8.0)
        .with_align(Align::Center)
        .node()
        .fill_width()
        .height_px(36.0 * crate::text::control_scale())
    }

    /// The chooser over a `viewport`-sized window: a centred card on the
    /// desktop and the whole window when compact. Stack it over the content.
    pub fn view<M: Clone + From<FileChooserMsg>>(
        &self,
        viewport: Size,
        breakpoint: Breakpoint,
    ) -> Node<M> {
        self.view_with(viewport, breakpoint, None)
    }

    /// [`view`](Self::view) with a row above the buttons for a save
    /// dialog's file name: `name` is the name field (a [`FieldBox`]).
    ///
    /// [`FieldBox`]: crate::widgets::FieldBox
    pub fn view_with<M: Clone + From<FileChooserMsg>>(
        &self,
        viewport: Size,
        breakpoint: Breakpoint,
        name: Option<Node<M>>,
    ) -> Node<M> {
        let compact = breakpoint == Breakpoint::Compact;
        let close = Node::icon_button(IconButton::new(IconName::Xmark, "Cancel").with_size(28.0))
            .on_click(M::from(FileChooserMsg::Cancel));
        let title = Row::new(vec![
            header(&self.title, None, Some(IconName::Folder)).grow(1.0),
            close,
        ])
        .with_align(Align::Center)
        .node()
        .fill_width()
        .height_px(36.0 * crate::text::control_scale());
        let up = Node::icon_button(
            IconButton::new(IconName::ChevronLeft, "Parent folder")
                .with_size(28.0)
                .disabled(self.dir.parent().is_none()),
        )
        .on_click(M::from(FileChooserMsg::Go(
            self.dir.parent().unwrap_or(&self.dir).to_path_buf(),
        )));
        let toolbar = Row::new(vec![up, self.crumbs::<M>(compact).grow(1.0)])
            .with_gap(8.0)
            .with_align(Align::Center)
            .node()
            .fill_width()
            .height_px(32.0 * crate::text::control_scale());
        let (width, height, padding, gap) = if compact {
            (viewport.width, viewport.height, 12.0, 10.0)
        } else {
            (
                (viewport.width - 32.0).clamp(0.0, 860.0),
                (viewport.height - 32.0).clamp(0.0, 580.0),
                16.0,
                12.0,
            )
        };
        // Title, toolbar, (compact places,) body, (name,) footer, and the
        // gaps.
        let name_height = if name.is_some() { 36.0 + gap } else { 0.0 };
        let fixed =
            36.0 + 32.0 + 36.0 + name_height + if compact { 36.0 + 4.0 * gap } else { 3.0 * gap };
        let body_height = (height - 2.0 * padding - fixed).max(0.0);
        let list = Node::panel_box(
            PanelBox::new(self.list::<M>(body_height - 8.0))
                .with_background(ColorToken::WindowPanel)
                .with_border(ColorToken::Edge)
                .with_radii(Radii::uniform(12.0))
                .with_padding(Insets::all(4.0)),
        )
        .grow(1.0)
        .fill_height();
        let mut children = vec![title, toolbar];
        let body = if compact {
            children.push(self.places::<M>(true));
            list
        } else {
            Row::new(vec![self.places::<M>(false), list, self.preview_pane()])
                .with_gap(12.0)
                .with_align(Align::Stretch)
                .node()
        };
        children.push(body.fill_width().height_px(body_height));
        if let Some(name) = name {
            children.push(
                Row::new(vec![
                    Node::label(Label::new("Name").secondary().with_style(TextStyle::body())),
                    name.grow(1.0),
                ])
                .with_gap(10.0)
                .with_align(Align::Center)
                .node()
                .fill_width()
                .height_px(36.0 * crate::text::control_scale()),
            );
        }
        children.push(self.footer(compact));
        let radius = if compact { 0.0 } else { 18.0 };
        let card = Node::panel_box(
            PanelBox::new(Column::new(children).with_gap(gap).node())
                .with_glass(WidgetGlass::Glass { floating: !compact })
                .with_radii(Radii::uniform(radius))
                .with_padding(Insets::all(padding)),
        )
        .width_px(width)
        .height_px(height)
        .on_click(M::from(FileChooserMsg::Inside));
        Node::stack(
            Stack::new(vec![
                scrim(0.38, M::from(FileChooserMsg::Cancel)),
                placed(
                    card,
                    (viewport.width - width) * 0.5,
                    (viewport.height - height) * 0.5,
                ),
            ])
            .with_align(Align::Stretch, Align::Stretch),
        )
        .fill_width()
        .fill_height()
    }
}

/// Folders, then files that pass `filter`, each sorted by name without
/// case. Every entry is looked at, but only the first [`MAX_ENTRIES`] in
/// that order are kept (a bounded heap), so a huge folder shows its first
/// items rather than a random readdir-order cut.
fn read_folder(dir: &Path, filter: FileFilter, hidden: bool) -> io::Result<Listing> {
    let mut kept = std::collections::BinaryHeap::with_capacity(MAX_ENTRIES + 1);
    let mut total = 0;
    for entry in crystal_sys::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        // Follow links, so a linked folder opens and a linked image shows.
        let Ok(metadata) = crystal_sys::fs::metadata(&path) else {
            continue;
        };
        let directory = metadata.is_dir();
        if !directory && !(metadata.is_file() && filter.matches(&path)) {
            continue;
        }
        total += 1;
        kept.push(Ranked(Entry {
            name,
            directory,
            size: metadata.len(),
        }));
        if kept.len() > MAX_ENTRIES {
            kept.pop();
        }
    }
    let entries = kept.into_sorted_vec().into_iter().map(|r| r.0).collect();
    Ok(Listing { entries, total })
}

/// A small, decoded copy of an image. The full image is dropped as soon as
/// it has been shrunk.
#[derive(Debug)]
pub struct Thumbnail {
    pub source_width: u32,
    pub source_height: u32,
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

impl Thumbnail {
    /// Decodes the PNG at `path` and shrinks it to fit
    /// `max_width`×`max_height`, keeping its shape.
    pub fn load_png(path: &Path, max_width: u32, max_height: u32) -> io::Result<Arc<Self>> {
        let image = crystal_renderer::open_png(path)?;
        Ok(Arc::new(Self::from_image(&image, max_width, max_height)))
    }

    /// Decodes the PNG, JPEG, or BMP at `path`, shrunk while decoding where
    /// the format allows, and fits it in `max_width`×`max_height`, keeping
    /// its shape and orientation.
    pub fn load_picture(path: &Path, max_width: u32, max_height: u32) -> io::Result<Arc<Self>> {
        let (image, (width, height)) =
            crate::wallpaper::open_picture_sized(path, max_width, max_height)?;
        let mut thumbnail = Self::from_image(&image, max_width, max_height);
        // The size shown is the file's, turned as the picture is.
        let turned = (image.width > image.height) != (width > height);
        (thumbnail.source_width, thumbnail.source_height) = if turned {
            (height, width)
        } else {
            (width, height)
        };
        Ok(Arc::new(thumbnail))
    }

    /// Decodes the PNG at `path` and center-crops it to a `size`×`size` square
    /// (cover scaling), suited for circular avatars.
    pub fn load_square_png(path: &Path, size: u32) -> io::Result<Arc<Self>> {
        let image = crystal_renderer::open_png(path)?;
        Ok(Arc::new(Self::from_image_cover(&image, size, size)))
    }

    pub fn from_image_cover(
        image: &crystal_renderer::ArgbImage,
        target_width: u32,
        target_height: u32,
    ) -> Self {
        let width = target_width.max(1);
        let height = target_height.max(1);
        let pixels = if (width, height) == (image.width, image.height) {
            image.pixels.clone()
        } else {
            crystal_renderer::scale_argb_cover(image, width, height)
        };
        Self {
            source_width: image.width,
            source_height: image.height,
            width,
            height,
            pixels,
        }
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    pub(crate) fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Decoded RGBA pixel buffer size in bytes (`width * height * 4`).
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.pixels.len().saturating_mul(std::mem::size_of::<u32>())
    }

    pub fn from_image(
        image: &crystal_renderer::ArgbImage,
        max_width: u32,
        max_height: u32,
    ) -> Self {
        let scale = (f64::from(max_width.max(1)) / f64::from(image.width.max(1)))
            .min(f64::from(max_height.max(1)) / f64::from(image.height.max(1)))
            .min(1.0);
        let width = ((f64::from(image.width) * scale).round() as u32).max(1);
        let height = ((f64::from(image.height) * scale).round() as u32).max(1);
        let pixels = if (width, height) == (image.width, image.height) {
            image.pixels.clone()
        } else {
            crystal_renderer::downscale_argb_box(
                &image.pixels,
                image.width,
                image.height,
                width,
                height,
            )
        };
        Self {
            source_width: image.width,
            source_height: image.height,
            width,
            height,
            pixels,
        }
    }

    /// The thumbnail, contained in whatever box the caller gives the node
    /// and centred, with `radius` corners.
    pub fn node<M>(self: &Arc<Self>, radius: f32) -> Node<M> {
        Node::custom(Arc::new(ThumbnailView {
            thumbnail: self.clone(),
            radius,
        }))
    }
}

#[derive(Debug)]
struct ThumbnailView {
    thumbnail: Arc<Thumbnail>,
    radius: f32,
}

impl CustomWidget for ThumbnailView {
    fn tag(&self) -> u64 {
        0x5448_554d
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, _: Rect) -> CustomDiff {
        match next.as_any().downcast_ref::<Self>() {
            Some(next)
                if Arc::ptr_eq(&next.thumbnail, &self.thumbnail) && next.radius == self.radius =>
            {
                CustomDiff::None
            }
            _ => CustomDiff::PaintAll,
        }
    }

    fn measure(&self, c: Constraints, _: Scale, _: Breakpoint, _: &TextEngine, _: &Theme) -> Size {
        c.constrain(Size::new(
            self.thumbnail.width as f32 * 0.5,
            self.thumbnail.height as f32 * 0.5,
        ))
    }

    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        _: Breakpoint,
        _: &WidgetState,
        _: &Theme,
        _: &mut TextEngine,
        _: &mut IconCache,
    ) {
        let t = &self.thumbnail;
        let fit = (rect.width / t.width as f32).min(rect.height / t.height as f32);
        let (width, height) = (t.width as f32 * fit, t.height as f32 * fit);
        let shown = Rect::new(
            rect.x + (rect.width - width) * 0.5,
            rect.y + (rect.height - height) * 0.5,
            width,
            height,
        );
        let px = scale.to_physical_rect(shown);
        canvas.blit_scaled(
            px.x,
            px.y,
            px.width,
            px.height,
            t.width,
            t.height,
            &t.pixels,
            true,
            scale.to_physical_u32(self.radius),
            crystal_renderer::RoundCorners::All,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crystal-chooser-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path, width: u32, height: u32) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&vec![0x80; (width * height * 3) as usize])
            .unwrap();
    }

    fn press(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            code: 0,
            pressed: true,
            modifiers: Default::default(),
            text: None,
            mapped: None,
            shortcut: None,
        }
    }

    #[test]
    fn typeahead_matches_a_typed_prefix() {
        let dir = temp("typeahead");
        for name in ["cat", "cobalt", "copper", "crate"] {
            std::fs::create_dir(dir.join(name)).unwrap();
        }
        let mut chooser = FileChooser::new("Choose", "Open", FileFilter::PNG, Some(&dir));
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        // Letters in quick succession narrow the prefix.
        assert_eq!(chooser.typeahead('c', at(0)), Some(0));
        chooser.select(0);
        assert_eq!(chooser.typeahead('o', at(100)), Some(1));
        chooser.select(1);
        assert_eq!(chooser.typeahead('P', at(200)), Some(2));
        chooser.select(2);
        // After a pause, a new search; one letter repeated steps on.
        assert_eq!(chooser.typeahead('c', at(2000)), Some(3));
        chooser.select(3);
        assert_eq!(chooser.typeahead('c', at(2100)), Some(0));
        // No match keeps the selection.
        assert_eq!(chooser.typeahead('z', at(5000)), None);
    }

    #[test]
    fn the_wallpaper_filter_previews_jpeg_and_bmp() {
        let dir = temp("wallpaper-formats");
        std::fs::write(
            dir.join("photo.JPG"),
            include_bytes!("../../../crystal-renderer/testdata/gradient-baseline.jpg"),
        )
        .unwrap();
        std::fs::write(dir.join("anim.webp"), "x").unwrap();
        let mut chooser = FileChooser::new("Choose", "Set", FileFilter::WALLPAPER, Some(&dir));
        let names: Vec<_> = chooser.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["photo.JPG"]);
        chooser.update(FileChooserMsg::Click(0));
        let preview = chooser.preview().unwrap();
        assert_eq!((preview.source_width, preview.source_height), (37, 21));
        assert_eq!(
            chooser.update(FileChooserMsg::Confirm),
            FileChooserEvent::Picked(dir.join("photo.JPG"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_folders_then_matching_files_and_picks_a_png() {
        let dir = temp("pick");
        std::fs::create_dir(dir.join("b-folder")).unwrap();
        std::fs::create_dir(dir.join(".hidden")).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        std::fs::write(dir.join("Broken.PNG"), "not a png").unwrap();
        write_png(&dir.join("a.png"), 64, 32);
        let mut chooser = FileChooser::new("Choose", "Open", FileFilter::PNG, Some(&dir));
        let names: Vec<_> = chooser.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["b-folder", "a.png", "Broken.PNG"]);

        // A file that does not decode cannot be chosen.
        assert_eq!(
            chooser.update(FileChooserMsg::Click(2)),
            FileChooserEvent::Changed
        );
        assert!(chooser.error.is_some() && chooser.preview.is_none());
        assert_eq!(
            chooser.update(FileChooserMsg::Confirm),
            FileChooserEvent::Unchanged
        );

        chooser.update(FileChooserMsg::Click(1));
        let preview = chooser.preview().unwrap();
        assert_eq!((preview.source_width, preview.source_height), (64, 32));
        assert_eq!(
            chooser.update(FileChooserMsg::Confirm),
            FileChooserEvent::Picked(chooser.dir().join("a.png"))
        );

        // A folder opens on click; Backspace returns and selects it.
        chooser.update(FileChooserMsg::Click(0));
        assert!(chooser.dir().ends_with("b-folder") && chooser.entries.is_empty());
        chooser.key(&press(Key::Backspace));
        assert_eq!(chooser.selected, Some(0));
        assert_eq!(
            chooser.key(&press(Key::Escape)),
            FileChooserEvent::Cancelled
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn starts_on_the_given_file_and_moves_with_the_keyboard() {
        let dir = temp("keys");
        for name in ["one.png", "two.png", "three.png"] {
            write_png(&dir.join(name), 4, 4);
        }
        let mut chooser = FileChooser::new(
            "Choose",
            "Open",
            FileFilter::PNG,
            Some(&dir.join("two.png")),
        );
        assert_eq!(chooser.selection(), Some(chooser.dir().join("two.png")));
        chooser.key(&press(Key::Down));
        assert_eq!(chooser.selection(), Some(chooser.dir().join("two.png")));
        chooser.key(&press(Key::Home));
        assert_eq!(chooser.selection(), Some(chooser.dir().join("one.png")));
        let mut typed = press(Key::Raw(20));
        typed.text = Some('T');
        chooser.key(&typed);
        assert_eq!(chooser.selection(), Some(chooser.dir().join("three.png")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn huge_folders_keep_their_first_entries_in_order_and_say_so() {
        let dir = temp("huge");
        let count = MAX_ENTRIES + 5;
        // Created last-first, so readdir order is not list order.
        for index in (0..count).rev() {
            std::fs::create_dir(dir.join(format!("folder-{index:05}"))).unwrap();
        }
        let chooser = FileChooser::new("Choose", "Open", FileFilter::PNG, Some(&dir));
        assert_eq!(chooser.entries.len(), MAX_ENTRIES);
        assert_eq!(chooser.truncated, Some(count));
        assert_eq!(chooser.entries[0].name, "folder-00000");
        assert_eq!(
            chooser.entries[MAX_ENTRIES - 1].name,
            format!("folder-{:05}", MAX_ENTRIES - 1)
        );
        assert!(chooser.source().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scrolling_builds_the_rows_that_come_into_view() {
        let dir = temp("scroll");
        for index in 0..60 {
            std::fs::create_dir(dir.join(format!("folder-{index:02}"))).unwrap();
        }
        let mut chooser = FileChooser::new("Choose", "Open", FileFilter::PNG, Some(&dir));
        chooser.visible.set(10.0 * ROW_HEIGHT);
        assert_eq!(
            chooser.update(FileChooserMsg::Scroll(30.0 * ROW_HEIGHT)),
            FileChooserEvent::Changed
        );
        let (_, first, last) = chooser.rows(10.0 * ROW_HEIGHT);
        assert!(first <= 30 && last >= 40, "{first}..{last}");
        // The same position again rebuilds nothing.
        assert_eq!(
            chooser.update(FileChooserMsg::Scroll(30.0 * ROW_HEIGHT)),
            FileChooserEvent::Unchanged
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn thumbnails_keep_their_shape_and_never_grow() {
        let image = crystal_renderer::ArgbImage {
            width: 1000,
            height: 250,
            pixels: vec![0xff00_0000; 250_000],
        };
        let t = Thumbnail::from_image(&image, 440, 280);
        assert_eq!((t.width, t.height, t.pixels.len()), (440, 110, 440 * 110));
        let small = crystal_renderer::ArgbImage {
            width: 8,
            height: 8,
            pixels: vec![0; 64],
        };
        let t = Thumbnail::from_image(&small, 440, 280);
        assert_eq!((t.width, t.height), (8, 8));
        assert_eq!(t.byte_len(), 8 * 8 * 4);
    }

    #[test]
    fn chooser_uses_bounded_thumbnail_cache_for_all_files() {
        let dir = temp("thumbs");
        write_png(&dir.join("sample.png"), 64, 32);
        let mut chooser = FileChooser::new("Open", "Open", FileFilter::ALL, Some(&dir));
        assert_eq!(chooser.thumbs.budget().max_entries, THUMB_MAX_ENTRIES);
        assert_eq!(chooser.thumbs.budget().max_bytes, THUMB_MAX_BYTES);
        // Wait briefly for the background thumbnail worker if it started.
        let deadline = Instant::now() + Duration::from_secs(2);
        while chooser.thumbs.is_working() && Instant::now() < deadline {
            if let Some(fd) = chooser.source() {
                let mut fds = [crystal_sys::poll::PollFd::readable(fd)];
                let _ = crystal_sys::poll::wait(&mut fds, Some(Duration::from_millis(50)));
            }
            chooser.poll();
        }
        assert!(chooser.thumbs.len() <= THUMB_MAX_ENTRIES);
        assert!(chooser.thumbs.decoded_bytes() <= THUMB_MAX_BYTES);
        assert!(chooser.source().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
