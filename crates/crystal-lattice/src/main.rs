mod archive;
mod desktop;
mod files;
mod flate;
mod listing;
mod menus;
mod ops;
mod view;
mod volumes;

use crystal_sys::{
    fd::{AsFd, OwnedFd},
    fs,
    watch::DirectoryWatcher,
};
use crystal_ui::config::Settings;
use crystal_ui::{
    App, Breakpoint, Redraw, Source, SourceSet, SurfaceId, SurfaceSpec, UpdateCx, ViewCx,
    anim::MotionPolicy,
    dnd,
    event::{Key, KeyEvent},
    geom::{Point, Size},
    runner::{self, Launch},
    thumbs,
    tree::Node,
    userdirs::{self, UserDir},
    widgets::{
        Dialog, Drawer, EditorPointer, InlineRename, MenuAnchor, MenuEvent, MenuResult, MenuState,
        TabSet, TextField,
    },
};
use files::{Entry, data_home, unique_destination};
use std::{
    io,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Instant,
};

const MAX_TABS: usize = 32;
const MAX_PINS: usize = 32;
const MAX_CHILDREN: usize = 16;
const WATCH_SOURCE: u32 = 0;
const FIRST_CHILD_SOURCE: u32 = 1;
const COMPRESS_SOURCE: u32 = u32::MAX - 1;
const LOGO_CACHE_SOURCE: u32 = u32::MAX - 2;
const THUMB_SOURCE: u32 = u32::MAX - 3;
const OPS_SOURCE: u32 = u32::MAX - 4;
const LIST_SOURCE: u32 = u32::MAX - 5;
/// File-operation batches waiting behind the running one.
const MAX_QUEUED_OPS: usize = 16;
const DRAG_THRESHOLD: f32 = 6.0;
const MAX_FILENAME_BYTES: usize = 255;

// Linux evdev key codes (input-event-codes.h) not yet named in
// crystal_ui::event::Key. Letter and digit shortcuts use `KeyEvent::shortcut`.
const KEY_F2: u32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewItem {
    Folder,
    TextFile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Grid,
    List,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortBy {
    Name,
    Modified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipOp {
    Cut,
    Copy,
}

struct Clipboard {
    path: PathBuf,
    op: ClipOp,
}

struct RenameState {
    path: PathBuf,
    edit: InlineRename,
}

struct PendingDrag {
    path: PathBuf,
    origin: Point,
    started: bool,
}

struct PendingRun {
    path: PathBuf,
    runner: String,
    /// What a launcher or Flatpak reference starts, shown in the question.
    runs: Option<String>,
}

enum EditKey {
    Edited,
    Moved,
    Ignored,
}

fn edit_key(edit: &mut InlineRename, key: &KeyEvent) -> EditKey {
    match key.key {
        Key::Delete => {
            edit.delete();
            EditKey::Edited
        }
        Key::Left | Key::Right | Key::Home | Key::End => {
            edit.move_caret(
                matches!(key.key, Key::Right | Key::End),
                matches!(key.key, Key::Home | Key::End),
            );
            EditKey::Moved
        }
        Key::Backspace => {
            edit.backspace();
            EditKey::Edited
        }
        _ => {
            if let Some(ch) = key.text {
                if edit.text.len() - edit.selection.len() + ch.len_utf8() <= MAX_FILENAME_BYTES {
                    edit.insert(ch);
                    return EditKey::Edited;
                }
                EditKey::Moved
            } else {
                EditKey::Ignored
            }
        }
    }
}

enum CompressDialog {
    Setup {
        source: PathBuf,
        parent: PathBuf,
        edit: InlineRename,
        error: Option<String>,
        format: archive::Format,
        formats: Vec<archive::Format>,
    },
    Running {
        job: archive::Job,
        snapshot: archive::Snapshot,
    },
    Finished {
        destination: PathBuf,
        size: u64,
        skipped: usize,
        extracted: bool,
    },
    Failed {
        name: String,
        error: String,
        extracting: bool,
    },
}

#[derive(Clone, Debug)]
struct TabState {
    path: PathBuf,
    selected: Option<PathBuf>,
    scroll: f32,
    collapsed: [bool; 2],
}

impl TabState {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            selected: None,
            scroll: 0.0,
            collapsed: [false; 2],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DropTarget {
    CurrentDir,
    Folder(PathBuf),
    Place(PathBuf),
    Tab(usize),
}

/// Desktop icons dropped into the ordered grid, placed once the worker has
/// made them: the paths and the slot.
type Arrivals = (Vec<PathBuf>, usize);

/// A file-operation batch running on its worker.
struct FileOps {
    job: ops::Job,
    snapshot: ops::Snapshot,
    /// Hidden from the window; progress shows in the status line.
    hidden: bool,
    /// Desktop icons dropped into the ordered grid, placed once they exist:
    /// the paths and the slot.
    arrivals: Option<Arrivals>,
}

/// What "Delete forever" is about to remove, waiting for confirmation.
#[derive(Clone, Debug, PartialEq)]
enum ConfirmDelete {
    Item(PathBuf),
    EmptyTrash,
}

/// A question about a drive or server: its address, or a password.
enum ServerPrompt {
    Connect {
        field: TextField,
        error: Option<String>,
    },
    Password {
        job: volumes::Job,
        title: String,
        field: TextField,
        error: Option<String>,
    },
    /// A new SFTP server's key fingerprints, to trust or not.
    Trust {
        job: volumes::Job,
        host: String,
        fingerprints: Vec<String>,
    },
}

/// A prompt's field has the keyboard as soon as it shows (its caret, and
/// composed input through the input method).
fn focused(field: TextField) -> TextField {
    field.set_focus(true);
    field
}

impl ServerPrompt {
    fn field(&self) -> Option<&TextField> {
        match self {
            Self::Connect { field, .. } | Self::Password { field, .. } => Some(field),
            Self::Trust { .. } => None,
        }
    }
}

/// Things done to drives, phones, and shares from the sidebar.
#[derive(Clone, Debug, PartialEq)]
enum VolumeMsg {
    Open(volumes::Drive),
    Eject(volumes::Drive),
    OpenPhone(volumes::Phone),
    ClosePhone(PathBuf),
    Disconnect(volumes::Share),
    Connect,
}

#[derive(Clone, Debug, PartialEq)]
enum Msg {
    Volume(VolumeMsg),
    PromptPointer(EditorPointer),
    PromptConfirm,
    PromptCancel,
    Go(PathBuf),
    Open(PathBuf),
    /// Confirms the first run of the program in `confirm_run`.
    Run,
    CompressStart,
    CompressCancel,
    CompressFormat(archive::Format),
    /// Deletes what `confirm_delete` names.
    ConfirmDelete,
    /// Stops the running file operation.
    OpsStop,
    /// Hides the running file operation's progress card.
    OpsHide,
    Select(Option<PathBuf>),
    NewTab(Option<PathBuf>),
    Tab(usize),
    CloseTab(usize),
    HoverTab(Option<usize>),
    DragDown(Point),
    DragMove(Point),
    DragUp(Point),
    New(NewItem),
    Group(usize),
    Scroll(f32),
    Layout(Layout),
    Sort(SortBy),
    ShowHidden,
    Context(Target, Point),
    Menu(MenuEvent),
    Action(Action),
    Drawer(bool),
    Swipe(f32, f32),
    Desktop(desktop::Action),
    Dismiss,
    Inside,
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    Item(PathBuf),
    Place(PathBuf),
    Shortcut(PathBuf),
    Background,
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Open(PathBuf),
    Launch(&'static str, PathBuf),
    Cut(PathBuf),
    Copy(PathBuf),
    Paste,
    Rename(PathBuf),
    Trash(PathBuf),
    Restore(PathBuf),
    Delete(PathBuf),
    EmptyTrash,
    Zip(PathBuf),
    Extract(PathBuf),
    CopyPath(PathBuf),
    Pin(PathBuf),
    PinTaskbar(PathBuf),
    Properties(PathBuf),
}

struct Lattice {
    home: PathBuf,
    trash: PathBuf,
    /// The XDG user directories that exist, for Places and folder emblems.
    user_dirs: Vec<(UserDir, PathBuf)>,
    tabs: TabSet<TabState>,
    entries: Vec<Entry>,
    selected: Option<PathBuf>,
    layout: Layout,
    sort_by: SortBy,
    show_hidden: bool,
    collapsed: [bool; 2],
    watch: Option<DirectoryWatcher>,
    watching_parent: bool,
    pins: Vec<PathBuf>,
    clipboard: Option<Clipboard>,
    rename: Option<RenameState>,
    reveal: Option<PathBuf>,
    scroll: f32,
    viewport: Size,
    /// Active pointer drag candidate.
    drag_origin: Option<PendingDrag>,
    /// Whether an incoming Wayland drag offers `text/uri-list`.
    drag_accepts_uri: bool,
    /// Actions offered by the incoming Wayland drag source.
    drag_source_actions: u32,
    /// Current highlighted drop target in window mode.
    drop_target: Option<DropTarget>,
    menu: Option<MenuState<Msg>>,
    dialog: Option<Dialog>,
    /// A program waiting for its first-run confirmation, and its runner.
    confirm_run: Option<PendingRun>,
    /// Interactive ZIP compression dialog and background job.
    compress: Option<CompressDialog>,
    drawer: Drawer,
    breakpoint: Breakpoint,
    /// The runner's motion policy, for the drawer and menus.
    motion: MotionPolicy,
    now: Instant,
    status: Option<String>,
    children: Vec<(Child, OwnedFd)>,
    open_menu: bool,
    desktop: Option<desktop::Desktop>,
    config: Settings,
    /// Drives, phones, and shares (Files windows only).
    volumes: Option<volumes::Volumes>,
    server: Option<ServerPrompt>,
    /// A passing message that is not an error.
    notice: Option<String>,
    /// Grid thumbnails for the folder on screen (Files windows only).
    thumbs: Option<thumbs::Thumbs>,
    /// The running copy, move, trash or delete, and those queued after it.
    file_ops: Option<FileOps>,
    queued_ops: std::collections::VecDeque<(Vec<ops::Op>, Option<Arrivals>)>,
    confirm_delete: Option<ConfirmDelete>,
    /// The folder on screen while a helper still reads it (a slow or hung
    /// mount).
    listing: Option<listing::Listing>,
}

impl Lattice {
    fn path(&self) -> &Path {
        &self.tabs.current().path
    }

    fn in_trash(&self) -> bool {
        self.path() == self.trash
    }

    fn save_active_tab_state(&mut self) {
        let tab = self.tabs.current_mut();
        tab.selected = self.selected.clone();
        tab.scroll = self.scroll;
        tab.collapsed = self.collapsed;
    }

    fn restore_active_tab(&mut self) -> io::Result<()> {
        let tab = self.tabs.current().clone();
        self.selected = tab.selected;
        self.reveal = None;
        self.scroll = tab.scroll;
        self.collapsed = tab.collapsed;
        self.entries.clear();
        self.drawer.set_open(false, self.now, self.motion);
        self.list(true)
    }

    fn reload(&mut self) -> io::Result<()> {
        self.list(false)
    }

    /// Reads the folder on a helper thread (with its watch when `watch`),
    /// waiting [`listing::WAIT`] for it; a slower one arrives through
    /// [`LIST_SOURCE`] while the window goes on.
    fn list(&mut self, watch: bool) -> io::Result<()> {
        // User directories live in home: the helper re-reads them when it
        // lists home, so a new ~/Music shows up in Places.
        let user_dirs = self.path() == self.home;
        // The desktop's folder is local, and watched another way.
        let watch = watch && self.desktop.is_none();
        if watch {
            self.watch = None;
        } else if self.desktop.is_some() && self.watch.is_none() {
            self.arm_watch();
        }
        let trashes = self
            .in_trash()
            .then(|| data_home().ok())
            .flatten()
            .filter(|data| self.trash == data.join("Trash/files"));
        let mut pending = listing::start(
            self.path().to_path_buf(),
            self.show_hidden || self.in_trash(),
            trashes,
            watch,
            user_dirs,
        )?;
        match pending.wait(listing::WAIT) {
            Some(listed) => {
                self.listing = None;
                self.apply_listing(listed?);
            }
            None => {
                self.listing = Some(pending);
                self.entries.clear();
            }
        }
        Ok(())
    }

    /// A slow folder's listing arrived.
    fn on_list_source(&mut self) -> Redraw {
        let Some(pending) = &mut self.listing else {
            return Redraw::None;
        };
        let Some(listed) = pending.take() else {
            return Redraw::None;
        };
        let current = pending.path() == self.tabs.current().path;
        self.listing = None;
        if !current {
            return Redraw::None;
        }
        match listed {
            Ok(listed) => self.apply_listing(listed),
            Err(error) => self.status = Some(error.to_string()),
        }
        Redraw::View
    }

    fn apply_listing(&mut self, listed: listing::Listed) {
        self.entries = listed.entries;
        if let Some(user_dirs) = listed.user_dirs {
            self.user_dirs = user_dirs;
        }
        if listed.watch.is_some() {
            self.watch = listed.watch;
        }
        if self.sort_by == SortBy::Modified {
            self.entries
                .sort_by_key(|entry| (!entry.directory, std::cmp::Reverse(entry.modified)));
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|p| !self.entries.iter().any(|e| &e.path == p))
        {
            self.selected = None;
        }
        self.refresh_desktop_programs(false);
        self.queue_thumbnails(true);
    }

    /// Asks for thumbnails of the files on screen and around them while
    /// the grid shows. `changed`: the files were read or reordered.
    fn queue_thumbnails(&mut self, changed: bool) {
        if self.thumbs.is_none() {
            return;
        }
        let Some(shown) = self.shown_files() else {
            return;
        };
        let folders = self.entries.partition_point(|entry| entry.directory);
        if let Some(thumbs) = &mut self.thumbs {
            thumbs.show(
                &self.tabs.current().path,
                &self.entries[folders..],
                |entry| std::borrow::Cow::Borrowed(entry.path.as_path()),
                shown,
                changed,
            );
        }
    }

    /// Opens `path` here or in a new tab. It is checked by reading it (on
    /// the helper, which a hung mount cannot freeze the window through); a
    /// folder that fails at once leaves the window where it was.
    fn navigate(&mut self, path: PathBuf, tab: bool) -> io::Result<()> {
        let previous = self.tabs.current().clone();
        if tab {
            if self.tabs.is_full() {
                return Ok(());
            }
            self.save_active_tab_state();
            if self.tabs.open(TabState::new(path)).is_err() {
                return Ok(());
            }
        } else {
            self.tabs.current_mut().path = path;
        }
        let entered = self.enter_tab();
        if entered.is_err() {
            if tab {
                let index = self.tabs.active();
                self.tabs.close(index);
            } else {
                *self.tabs.current_mut() = previous;
            }
            let _ = self.restore_active_tab();
        }
        entered
    }

    fn arm_watch(&mut self) {
        self.watch = DirectoryWatcher::new(self.path()).ok();
        self.watching_parent = self.watch.is_none() && self.desktop.is_some();
        if self.watching_parent {
            self.watch = self
                .path()
                .parent()
                .and_then(|parent| DirectoryWatcher::new(parent).ok());
        }
    }

    fn enter_tab(&mut self) -> io::Result<()> {
        self.selected = None;
        self.reveal = None;
        self.scroll = 0.0;
        self.entries.clear();
        self.drawer.set_open(false, self.now, self.motion);
        if self.desktop.is_some() {
            self.arm_watch();
        }
        self.list(true)
    }

    fn spawn_settings(&mut self, page: &str) -> io::Result<()> {
        let mut command = Command::new(std::env::current_exe()?.with_file_name("crystal-refract"));
        command.args(["--page", page]);
        self.launch(command)
    }

    fn spawn(&mut self, program: &str, path: &Path) -> io::Result<()> {
        let mut command = if program.starts_with("crystal-") {
            let sibling = std::env::current_exe()?.with_file_name(program);
            if fs::metadata(&sibling).is_ok_and(|metadata| metadata.is_file()) {
                Command::new(sibling)
            } else {
                Command::new(program)
            }
        } else {
            Command::new(program)
        };
        if program == "crystal-onyx" {
            if listing::is_directory(path) {
                command.current_dir(path);
            } else {
                let path = path.to_str().ok_or(io::ErrorKind::InvalidData)?;
                let quoted = path.replace('\'', "'\"'\"'");
                command.args([
                    "--command",
                    &format!("cat -- '{quoted}'; exec \"${{SHELL:-/bin/sh}}\""),
                ]);
            }
        } else {
            command.arg(path);
        }
        self.launch(command)
    }

    fn launch(&mut self, mut command: Command) -> io::Result<()> {
        if self.children.len() == MAX_CHILDREN {
            return Err(io::Error::other("Too many pending launches"));
        }
        let mut child = crystal_sys::process::spawn(&mut command)?;
        let fd = match crystal_sys::process::exit_notifier(&child) {
            Ok(fd) => fd,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        self.children.push((child, fd));
        Ok(())
    }

    fn open(&mut self, path: PathBuf) -> io::Result<()> {
        let metadata = fs::metadata(&path)?;
        if metadata.is_dir() {
            if self.desktop.is_some() {
                return self.spawn("crystal-lattice", &path);
            }
            return self.navigate(path, false);
        }
        match runner::prepare(self.config.current(), &path)? {
            Some(Launch::Ready(command)) => return self.launch(command),
            Some(Launch::Confirm { runner, runs }) => {
                self.menu = None;
                self.confirm_run = Some(PendingRun { path, runner, runs });
                return Ok(());
            }
            None => {}
        }
        let opener = std::env::var("CRYSTAL_FILE_OPENER").unwrap_or_else(|_| "xdg-open".into());
        self.spawn(&opener, &path)
    }

    fn confirm_run(&mut self) -> io::Result<()> {
        let Some(PendingRun { path, .. }) = self.confirm_run.take() else {
            return Ok(());
        };
        let command = runner::confirm(self.config.current(), &path)?;
        self.launch(command)
    }

    /// Adds `path` to the taskbar, or removes it when it is pinned.
    fn toggle_taskbar_pin(&mut self, path: &Path) -> io::Result<()> {
        let canonical = fs::canonicalize(path)?;
        let pin = canonical.to_str().ok_or(io::ErrorKind::InvalidData)?;
        let _ = self.config.reload();
        let mut config = self.config.current().clone();
        let mut pinned = false;
        if let Some(index) = config.taskbar_pins.iter().position(|p| p == pin) {
            config.taskbar_pins.remove(index);
        } else if config.taskbar_pins.len() < crystal_config::MAX_TASKBAR_PINS {
            config.taskbar_pins.push(pin.to_owned());
            pinned = true;
        } else {
            return Err(io::Error::other("The taskbar is full"));
        }
        self.config.save(config).map_err(io::Error::other)?;
        if pinned
            && let Some(logo) = self
                .desktop_program_logo(path)
                .or_else(|| self.desktop_program_logo(&canonical))
        {
            crystal_ui::appicon::save_cached_pin_logo(pin, &logo);
        }
        Ok(())
    }

    /// Whether `path` is pinned to the taskbar.
    fn taskbar_pinned(&self, path: &Path) -> bool {
        fs::canonicalize(path).is_ok_and(|path| {
            path.to_str()
                .is_some_and(|pin| self.config.current().taskbar_pins.iter().any(|p| p == pin))
        })
    }

    fn begin_rename(&mut self, path: PathBuf) -> io::Result<()> {
        let name = view::basename(&path);
        let stem = if fs::metadata(&path)?.is_dir() {
            name.len()
        } else {
            Path::new(&name)
                .file_stem()
                .map_or(name.len(), |stem| stem.len())
        };
        self.selected = Some(path.clone());
        self.reveal = Some(path.clone());
        self.rename = Some(RenameState {
            path,
            edit: InlineRename::new(name, stem),
        });
        Ok(())
    }

    fn finish_rename(&mut self) -> io::Result<()> {
        let Some(RenameState { path, edit }) = &self.rename else {
            return Ok(());
        };
        files::validate_filename(&edit.text)?;
        let destination = path.with_file_name(&edit.text);
        if &destination != path {
            let (from, to) = (path.clone(), destination.clone());
            listing::within(path, move || fs::rename_noreplace(&from, &to))?;
            self.rename = None;
            self.selected = Some(destination);
            self.reload()?;
        }
        self.rename = None;
        self.reveal = self.selected.clone();
        Ok(())
    }

    fn volume(&mut self, action: VolumeMsg) {
        self.drawer.set_open(false, self.now, self.motion);
        if self.volumes.is_none() {
            return;
        }
        let job = match action {
            VolumeMsg::Open(drive) => match &drive.mount {
                Some(mount) => {
                    let mount = mount.clone();
                    let _ = self.navigate(mount, false);
                    return;
                }
                None if drive.locked => {
                    self.server = Some(ServerPrompt::Password {
                        title: format!("Unlock {}", drive.label),
                        job: volumes::Job::Unlock {
                            object: drive.object,
                            password: Default::default(),
                        },
                        field: focused(TextField::password()),
                        error: None,
                    });
                    return;
                }
                None => volumes::Job::Mount(drive.object),
            },
            VolumeMsg::Eject(drive) => {
                self.leave(drive.mount.as_deref());
                if drive.ejectable {
                    volumes::Job::Eject(drive)
                } else {
                    volumes::Job::Unmount(drive)
                }
            }
            VolumeMsg::OpenPhone(phone) => match &phone.mount {
                Some(mount) => {
                    let mount = mount.clone();
                    let _ = self.navigate(mount, false);
                    return;
                }
                None => volumes::Job::OpenPhone(phone),
            },
            VolumeMsg::ClosePhone(mount) => {
                self.leave(Some(&mount));
                volumes::Job::ClosePhone(mount)
            }
            VolumeMsg::Disconnect(share) => {
                self.leave(Some(&share.mount));
                volumes::Job::Disconnect(share)
            }
            VolumeMsg::Connect => {
                self.server = Some(ServerPrompt::Connect {
                    field: focused(TextField::new(String::new())),
                    error: None,
                });
                return;
            }
        };
        self.start_volume_job(job);
    }

    fn start_volume_job(&mut self, job: volumes::Job) {
        if let Some(volumes) = &mut self.volumes
            && !volumes.start(job)
        {
            self.notice = None;
            self.status = Some("Wait for the drive and server work under way to finish".into());
        }
    }

    /// Leaves a folder on a drive about to go away, so the window does not
    /// hold it busy.
    fn leave(&mut self, mount: Option<&Path>) {
        if let Some(mount) = mount
            && self.path().starts_with(mount)
        {
            let home = self.home.clone();
            let _ = self.navigate(home, false);
        }
        self.watch = None;
        if self.desktop.is_some() {
            self.arm_watch();
        } else {
            let _ = self.list(true);
        }
    }

    fn confirm_server(&mut self) {
        let Some(prompt) = self.server.take() else {
            return;
        };
        let job = match prompt {
            ServerPrompt::Connect { field, .. } => {
                let text = field.take_text();
                if let Err(error) = volumes::Server::parse(&text) {
                    self.server = Some(ServerPrompt::Connect {
                        field: focused(TextField::new(text)),
                        error: Some(error.into()),
                    });
                    return;
                }
                volumes::Job::Connect {
                    address: text,
                    password: Default::default(),
                    host_keys: None,
                }
            }
            // Straight from the masked field into a zeroing string.
            ServerPrompt::Password { job, field, .. } => match job {
                volumes::Job::Unlock { object, .. } => volumes::Job::Unlock {
                    object,
                    password: field.take_secret(),
                },
                volumes::Job::Connect {
                    address, host_keys, ..
                } => volumes::Job::Connect {
                    address,
                    password: field.take_secret(),
                    host_keys,
                },
                other => other,
            },
            ServerPrompt::Trust { job, .. } => job,
        };
        self.notice = Some("Connecting…".into());
        self.start_volume_job(job);
    }

    fn volume_done(&mut self, result: volumes::JobResult) {
        self.notice = None;
        match result {
            volumes::JobResult::Opened(path) => {
                if let Err(error) = self.navigate(path, false) {
                    self.status = Some(error.to_string());
                }
            }
            volumes::JobResult::Done(message) => self.notice = Some(message),
            volumes::JobResult::NeedsPassword(job, error) => {
                let title = match &job {
                    volumes::Job::Connect { address, .. } => format!("Connect to {address}"),
                    _ => "Unlock the drive".to_owned(),
                };
                self.server = Some(ServerPrompt::Password {
                    job,
                    title,
                    field: focused(TextField::password()),
                    error,
                });
            }
            volumes::JobResult::TrustHost {
                job,
                host,
                fingerprints,
            } => {
                self.server = Some(ServerPrompt::Trust {
                    job,
                    host,
                    fingerprints,
                });
            }
            volumes::JobResult::Failed(message) => self.status = Some(message),
        }
    }

    fn action(&mut self, action: Action, cx: &mut UpdateCx) -> io::Result<()> {
        match action {
            Action::Open(path) => self.open(path),
            Action::Launch(program, path) => self.spawn(program, &path),
            Action::Cut(path) => {
                self.clipboard = Some(Clipboard {
                    path,
                    op: ClipOp::Cut,
                });
                Ok(())
            }
            Action::Copy(path) => {
                self.clipboard = Some(Clipboard {
                    path,
                    op: ClipOp::Copy,
                });
                Ok(())
            }
            Action::Paste => {
                if self.in_trash() {
                    return Ok(());
                }
                if let Some(clip) = self.clipboard.as_ref() {
                    let into = ops::Dest::Into(self.path().to_path_buf());
                    let op = match clip.op {
                        ClipOp::Cut => ops::Op::Move(clip.path.clone(), into),
                        ClipOp::Copy => ops::Op::Copy(clip.path.clone(), into),
                    };
                    if clip.op == ClipOp::Cut {
                        self.clipboard = None;
                    }
                    self.start_ops(vec![op], None)?;
                }
                Ok(())
            }
            Action::Rename(path) => self.begin_rename(path),
            Action::Trash(path) => self.start_ops(vec![ops::Op::Trash(path)], None),
            Action::Restore(path) => self.start_ops(vec![ops::Op::Restore(path)], None),
            // Both cannot be undone: ask first.
            Action::Delete(path) => {
                self.confirm_delete = Some(ConfirmDelete::Item(path));
                Ok(())
            }
            Action::EmptyTrash => {
                self.confirm_delete = Some(ConfirmDelete::EmptyTrash);
                Ok(())
            }
            Action::Zip(path) => self.begin_compress(path),
            Action::Extract(path) => self.begin_extract(path),
            Action::CopyPath(path) => {
                cx.set_clipboard(path.to_string_lossy());
                Ok(())
            }
            Action::Pin(path) => {
                if let Some(index) = self.pins.iter().position(|p| p == &path) {
                    self.pins.remove(index);
                } else if self.pins.len() < MAX_PINS {
                    self.pins.push(path);
                }
                Ok(())
            }
            Action::PinTaskbar(path) => self.toggle_taskbar_pin(&path),
            Action::Properties(path) => {
                self.dialog = Some(view::properties(&path, files::is_trashed(&path))?);
                Ok(())
            }
        }
    }

    /// Runs `batch` on the file-operation worker, or queues it behind the
    /// one running. `arrivals` are desktop icons to place once they exist.
    fn start_ops(&mut self, batch: Vec<ops::Op>, arrivals: Option<Arrivals>) -> io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        if self.file_ops.is_some() {
            if self.queued_ops.len() >= MAX_QUEUED_OPS {
                return Err(io::Error::other(
                    "Too many file operations are waiting. Try again once they finish.",
                ));
            }
            self.queued_ops.push_back((batch, arrivals));
            return Ok(());
        }
        let job = ops::Job::start(batch, data_home()?)?;
        let snapshot = job.snapshot();
        self.file_ops = Some(FileOps {
            job,
            snapshot,
            hidden: false,
            arrivals,
        });
        Ok(())
    }

    /// The Trashes of other disks, when this window's Trash is the user's.
    fn other_trashes(&self) -> Vec<PathBuf> {
        match data_home() {
            Ok(data) if self.trash == data.join("Trash/files") => files::other_trashes(&data),
            _ => Vec::new(),
        }
    }

    fn confirm_delete(&mut self) -> io::Result<()> {
        let batch = match self.confirm_delete.take() {
            Some(ConfirmDelete::Item(path)) => vec![ops::Op::Delete(path)],
            Some(ConfirmDelete::EmptyTrash) => {
                let mut trashes = vec![self.trash.clone()];
                trashes.extend(self.other_trashes());
                vec![ops::Op::EmptyTrash(trashes)]
            }
            None => return Ok(()),
        };
        self.start_ops(batch, None)
    }

    /// Takes the worker's progress; once it is done, shows the result and
    /// starts the next queued batch.
    fn on_ops_source(&mut self) -> Redraw {
        let Some(running) = &mut self.file_ops else {
            return Redraw::None;
        };
        let snapshot = running.job.progress();
        if snapshot.phase == ops::Phase::Running {
            if running.hidden {
                self.notice = Some(ops_summary(&snapshot));
            }
            running.snapshot = snapshot;
            return Redraw::View;
        }
        let finished = self.file_ops.take();
        if finished.as_ref().is_some_and(|ops| ops.hidden) {
            self.notice = None;
        }
        match &snapshot.phase {
            ops::Phase::Failed(error) => self.status = Some(error.clone()),
            ops::Phase::Cancelled => self.notice = Some("Stopped".into()),
            _ => {}
        }
        self.after_ops(finished.and_then(|ops| ops.arrivals), snapshot.created);
        while let Some((batch, arrivals)) = self.queued_ops.pop_front() {
            match self.start_ops(batch, arrivals) {
                Ok(()) => break,
                Err(error) => self.status = Some(error.to_string()),
            }
        }
        Redraw::View
    }

    /// Shows what a finished batch changed.
    fn after_ops(&mut self, arrivals: Option<Arrivals>, created: Option<PathBuf>) {
        if self.desktop.is_none() || listing::is_directory(self.path()) {
            let _ = self.reload();
        }
        if let Some(created) = created
            && created.parent() == Some(self.path())
            && self.desktop.is_none()
        {
            self.selected = Some(created.clone());
            self.reveal = Some(created);
        }
        if let Some((arrived, slot)) = arrivals
            && let Some(desk) = self.desktop.as_mut()
            && desk.move_to(&self.entries, &arrived, slot)
        {
            desk.save_layout();
        }
    }

    /// Stops the running batch at once, and drops the queue. A worker
    /// stuck on a hung mount finishes on its own.
    fn stop_ops(&mut self) {
        if self.file_ops.take().is_some() {
            self.queued_ops.clear();
            self.notice = Some("Stopped".into());
            self.after_ops(None, None);
        }
    }

    fn begin_compress(&mut self, path: PathBuf) -> io::Result<()> {
        if matches!(self.compress, Some(CompressDialog::Running { .. })) {
            return Ok(());
        }
        let parent = path
            .parent()
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_path_buf();
        let format = archive::Format::Zip;
        let name = archive::default_archive_name(&path, format)?;
        let stem = name.len() - format.extension().len();
        self.menu = None;
        self.dialog = None;
        self.confirm_run = None;
        self.rename = None;
        self.compress = Some(CompressDialog::Setup {
            source: path,
            parent,
            edit: InlineRename::new(name, stem),
            error: None,
            format,
            formats: archive::Format::available(),
        });
        Ok(())
    }

    fn begin_extract(&mut self, path: PathBuf) -> io::Result<()> {
        if matches!(self.compress, Some(CompressDialog::Running { .. })) {
            return Ok(());
        }
        self.menu = None;
        self.rename = None;
        let job = archive::start_extract(path)?;
        let snapshot = job.snapshot();
        self.compress = Some(CompressDialog::Running { job, snapshot });
        Ok(())
    }

    /// Switches the archive format, keeping the typed name.
    fn set_compress_format(&mut self, chosen: archive::Format) {
        if let Some(CompressDialog::Setup {
            edit,
            format,
            error,
            ..
        }) = &mut self.compress
        {
            let name = archive::with_extension(&edit.text, chosen);
            let stem = name.len() - chosen.extension().len();
            *edit = InlineRename::new(name, stem);
            *format = chosen;
            *error = None;
        }
    }

    fn start_compress(&mut self) -> io::Result<()> {
        let Some(CompressDialog::Setup {
            source,
            parent,
            edit,
            error,
            format,
            ..
        }) = &mut self.compress
        else {
            return Ok(());
        };
        if let Err(err) = files::validate_filename(&edit.text) {
            *error = Some(err.to_string());
            return Ok(());
        }
        let mut filename = edit.text.clone();
        if !filename.to_ascii_lowercase().ends_with(format.extension()) {
            filename.push_str(format.extension());
        }
        if filename.len() > 255 {
            *error = Some("Archive name is too long".into());
            return Ok(());
        }
        let destination = parent.join(&filename);
        if fs::symlink_metadata(&destination).is_ok() {
            *error = Some("An item with that name already exists".into());
            return Ok(());
        }
        match archive::start(source.clone(), destination, *format) {
            Ok(job) => {
                let snapshot = job.snapshot();
                self.compress = Some(CompressDialog::Running { job, snapshot });
            }
            Err(err) => {
                *error = Some(err.to_string());
            }
        }
        Ok(())
    }

    fn cancel_compress(&mut self) {
        if let Some(CompressDialog::Running { job, .. }) = &self.compress {
            job.cancel();
        } else {
            self.compress = None;
        }
    }

    fn handle(&mut self, msg: Msg, cx: &mut UpdateCx) -> io::Result<Redraw> {
        if self.rename.is_some()
            && !matches!(
                msg,
                Msg::Inside
                    | Msg::Scroll(_)
                    | Msg::Desktop(
                        desktop::Action::Start(_)
                            | desktop::Action::Drag(_)
                            | desktop::Action::End(_)
                    )
            )
        {
            self.finish_rename()?;
        }
        match msg {
            Msg::Volume(action) => self.volume(action),
            Msg::PromptPointer(event) => {
                if let Some(field) = self.server.as_ref().and_then(ServerPrompt::field) {
                    field.pointer(event, cx.modifiers().shift);
                }
            }
            Msg::PromptConfirm => self.confirm_server(),
            Msg::PromptCancel => self.server = None,
            Msg::Go(path) => self.navigate(path, false)?,
            Msg::Open(path) => self.open(path)?,
            Msg::Run => self.confirm_run()?,
            Msg::CompressStart => self.start_compress()?,
            Msg::CompressCancel => self.cancel_compress(),
            Msg::CompressFormat(format) => self.set_compress_format(format),
            Msg::ConfirmDelete => self.confirm_delete()?,
            Msg::OpsStop => self.stop_ops(),
            Msg::OpsHide => {
                if let Some(running) = &mut self.file_ops {
                    running.hidden = true;
                    self.notice = Some(ops_summary(&running.snapshot));
                }
            }
            Msg::Select(path) => self.selected = path.filter(|p| p.parent() == Some(self.path())),
            Msg::NewTab(path) => self.navigate(path.unwrap_or_else(|| self.path().into()), true)?,
            Msg::Tab(index) if index < self.tabs.len() && index != self.tabs.active() => {
                self.save_active_tab_state();
                self.tabs.select(index);
                self.restore_active_tab()?;
            }
            Msg::CloseTab(index) if self.tabs.len() > 1 && index < self.tabs.len() => {
                self.save_active_tab_state();
                self.tabs.close(index);
                self.restore_active_tab()?;
            }
            Msg::HoverTab(hovered) => {
                if !self.tabs.set_hovered(hovered) {
                    return Ok(Redraw::None);
                }
            }
            Msg::DragDown(point) => {
                if self.rename.is_some() || self.in_trash() {
                    self.drag_origin = None;
                    return Ok(Redraw::None);
                }
                let point = cx.pointer().unwrap_or(point);
                self.drag_origin = self.entry_at(point).map(|entry| PendingDrag {
                    path: entry.path.clone(),
                    origin: point,
                    started: false,
                });
                return Ok(Redraw::None);
            }
            Msg::DragMove(point) => {
                let point = cx.pointer().unwrap_or(point);
                if let Some(drag) = self.drag_origin.as_mut()
                    && !drag.started
                    && (point.x - drag.origin.x).abs() + (point.y - drag.origin.y).abs()
                        > DRAG_THRESHOLD
                {
                    drag.started = true;
                    let dragged_path = drag.path.clone();
                    let label = view::basename(&dragged_path);
                    cx.start_file_drag(
                        vec![dragged_path],
                        dnd::action::COPY | dnd::action::MOVE,
                        Some(label),
                    );
                }
                return Ok(Redraw::None);
            }
            Msg::DragUp(_) => {
                self.drag_origin = None;
                return Ok(Redraw::None);
            }
            Msg::New(kind) if !self.in_trash() => {
                if self.desktop.is_some() && !listing::is_directory(self.path()) {
                    fs::create_dir_all(self.path())?;
                    self.arm_watch();
                }
                let is_folder = kind == NewItem::Folder;
                let name = match kind {
                    NewItem::Folder => "New folder",
                    NewItem::TextFile => "New text file.txt",
                };
                let folder = self.path().to_path_buf();
                let path = listing::within(self.path(), move || {
                    let path = unique_destination(&folder, name.as_ref());
                    match kind {
                        NewItem::Folder => fs::create_dir(&path)?,
                        NewItem::TextFile => {
                            fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&path)?;
                        }
                    }
                    Ok(path)
                })?;
                self.collapsed[usize::from(!is_folder)] = false;
                self.reload()?;
                self.begin_rename(path)?;
            }
            Msg::Group(index) => self.collapsed[index] = !self.collapsed[index],
            Msg::Scroll(offset) => {
                self.scroll_to(offset);
            }
            Msg::Layout(layout) => {
                self.layout = layout;
                self.scroll = 0.0;
                self.reveal = None;
                self.queue_thumbnails(true);
            }
            Msg::Sort(sort_by) => {
                self.sort_by = sort_by;
                if let Some(desk) = self.desktop.as_mut() {
                    desk.set_custom(false);
                }
                self.reload()?;
            }
            Msg::ShowHidden => {
                let _ = self.config.reload();
                let mut config = self.config.current().clone();
                let next = !config.show_hidden_files();
                config.set_show_hidden_files(next);
                self.config.save(config).map_err(io::Error::other)?;
                self.show_hidden = next;
                if self.desktop.is_none() || listing::is_directory(self.path()) {
                    self.reload()?;
                }
            }
            Msg::Context(target, point) => {
                let point = cx.pointer().unwrap_or(point);
                self.breakpoint = cx.breakpoint().unwrap_or(self.breakpoint);
                self.selected = match &target {
                    Target::Item(path) => Some(path.clone()),
                    _ => None,
                };
                self.menu = Some(MenuState::new(
                    self.menu_spec(target),
                    self.breakpoint,
                    MenuAnchor::Point(point),
                    self.now,
                    self.motion,
                ));
            }
            Msg::Menu(event) => {
                let Some(menu) = &mut self.menu else {
                    return Ok(Redraw::None);
                };
                let result = menu.update(event, self.now, self.motion);
                return self.menu_result(result, cx);
            }
            Msg::Action(action) => self.action(action, cx)?,
            Msg::Desktop(action) => self.desktop_action(action, cx)?,
            Msg::Drawer(open) => self.drawer.set_open(open, self.now, self.motion),
            Msg::Swipe(dx, dy) if dx > 40.0 && dx > dy.abs() => {
                self.drawer.set_open(true, self.now, self.motion)
            }
            Msg::Dismiss => {
                self.menu = None;
                self.dialog = None;
                self.confirm_run = None;
                self.confirm_delete = None;
                if !matches!(self.compress, Some(CompressDialog::Running { .. })) {
                    self.compress = None;
                }
                self.drawer.set_open(false, self.now, self.motion);
            }
            _ => return Ok(Redraw::None),
        }
        Ok(Redraw::View)
    }

    fn menu_result(&mut self, result: MenuResult<Msg>, cx: &mut UpdateCx) -> io::Result<Redraw> {
        match result {
            MenuResult::Ignored => Ok(Redraw::None),
            MenuResult::Changed => Ok(Redraw::View),
            MenuResult::Dismiss => {
                self.menu = None;
                Ok(Redraw::View)
            }
            MenuResult::Action(msg) => {
                self.menu = None;
                self.handle(msg, cx)?;
                Ok(Redraw::View)
            }
        }
    }

    fn report(&mut self, result: io::Result<Redraw>) -> Redraw {
        match result {
            Ok(redraw) => {
                if self.status.take().is_some() {
                    Redraw::View
                } else {
                    redraw
                }
            }
            Err(e) => {
                self.status = Some(e.to_string());
                Redraw::View
            }
        }
    }

    fn send_drag_acceptance(&self, cx: &mut UpdateCx) {
        let supported = dnd::action::COPY | dnd::action::MOVE;
        let preferred =
            if cx.modifiers().ctrl || (self.drag_source_actions & dnd::action::MOVE) == 0 {
                dnd::action::COPY
            } else {
                dnd::action::MOVE
            };
        cx.accept_drag(Some(dnd::MIME_URI_LIST.to_owned()), supported, preferred);
    }

    fn window_drop(
        &mut self,
        target: DropTarget,
        action: u32,
        paths: &[PathBuf],
    ) -> io::Result<()> {
        let destination_dir = match target {
            DropTarget::Folder(dir) | DropTarget::Place(dir) => dir,
            DropTarget::Tab(idx) if idx < self.tabs.len() => self.tabs[idx].path.clone(),
            _ => self.path().to_path_buf(),
        };
        let is_copy = action == dnd::action::COPY;
        let mut batch = Vec::new();
        for src in paths {
            // A folder cannot go into itself or into a folder inside it.
            if destination_dir.starts_with(src) {
                continue;
            }
            if destination_dir == self.trash {
                if !files::is_trashed(src) {
                    batch.push(ops::Op::Trash(src.clone()));
                }
                continue;
            }
            if !is_copy && src.parent() == Some(destination_dir.as_path()) {
                continue;
            }
            if src.file_name().is_none() {
                continue;
            }
            let into = ops::Dest::Into(destination_dir.clone());
            batch.push(if is_copy {
                ops::Op::Copy(src.clone(), into)
            } else {
                ops::Op::Move(src.clone(), into)
            });
        }
        self.start_ops(batch, None)
    }
    fn on_compress_source(&mut self) -> Redraw {
        let Some(CompressDialog::Running { job, snapshot }) = &mut self.compress else {
            return Redraw::None;
        };
        let next = job.progress();
        match next.phase {
            archive::Phase::Scanning | archive::Phase::Writing => {
                *snapshot = next;
                Redraw::View
            }
            archive::Phase::Done { size, skipped } => {
                let destination = job.destination().to_path_buf();
                let extracted = job.extracting();
                self.compress = Some(CompressDialog::Finished {
                    destination: destination.clone(),
                    size,
                    skipped,
                    extracted,
                });
                if self.desktop.is_none() || listing::is_directory(self.path()) {
                    let _ = self.reload();
                }
                if destination.parent() == Some(self.path()) {
                    self.selected = Some(destination.clone());
                    self.reveal = Some(destination);
                }
                Redraw::View
            }
            archive::Phase::Cancelled => {
                self.compress = None;
                Redraw::View
            }
            archive::Phase::Error(error) => {
                let name = view::basename(job.destination());
                let extracting = job.extracting();
                self.compress = Some(CompressDialog::Failed {
                    name,
                    error,
                    extracting,
                });
                Redraw::View
            }
        }
    }

    fn sync_config(&mut self, config: &Settings) -> Redraw {
        let changed = self.config.current() != config.current();
        self.config = config.clone();
        self.motion = config.motion_policy();
        if !changed {
            return Redraw::None;
        }
        let show_hidden = self.config.current().show_hidden_files();
        if self.show_hidden != show_hidden {
            self.show_hidden = show_hidden;
            if self.desktop.is_none() || listing::is_directory(self.path()) {
                let _ = self.reload();
            }
        }
        self.refresh_desktop_programs(true);
        Redraw::View
    }

    fn on_watch_source(&mut self) -> Redraw {
        if let Some(watch) = &mut self.watch {
            match watch.changed() {
                Ok(true) => {}
                Ok(false) => return Redraw::None,
                Err(e) => {
                    self.watch = None;
                    return self.report(Err(e));
                }
            }
        }
        if self.desktop.is_some() {
            let exists = listing::is_directory(self.path());
            if self.watching_parent == exists {
                self.arm_watch();
            }
            if !exists {
                if self.entries.is_empty() {
                    return Redraw::None;
                }
                self.entries.clear();
                self.selected = None;
                return Redraw::View;
            }
        }
        let result = self.reload().map(|()| Redraw::View);
        self.report(result)
    }

    fn overlay_key(&mut self, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if let Some(prompt) = &self.server {
            return Some(match key.key {
                Key::Escape => self.update(Msg::PromptCancel, cx),
                Key::Enter => self.update(Msg::PromptConfirm, cx),
                _ => match prompt.field() {
                    Some(field) => field.key(key, cx).redraw(),
                    None => Redraw::None,
                },
            });
        }
        if let Some(menu) = &mut self.menu {
            let event = menu.key(key, self.now, self.motion);
            let result = self.menu_result(event, cx);
            return Some(self.report(result));
        }
        if let Some(compress) = &mut self.compress {
            return Some(match compress {
                CompressDialog::Setup { edit, error, .. } => match key.key {
                    Key::Escape => {
                        self.compress = None;
                        Redraw::View
                    }
                    Key::Enter => self.update(Msg::CompressStart, cx),
                    _ => match edit_key(edit, key) {
                        EditKey::Edited => {
                            *error = None;
                            Redraw::View
                        }
                        EditKey::Moved => Redraw::View,
                        EditKey::Ignored => Redraw::None,
                    },
                },
                CompressDialog::Running { job, .. } => {
                    if key.key == Key::Escape {
                        job.cancel();
                        Redraw::View
                    } else {
                        Redraw::None
                    }
                }
                CompressDialog::Finished { .. } | CompressDialog::Failed { .. } => {
                    if matches!(key.key, Key::Enter | Key::Escape) {
                        self.compress = None;
                        Redraw::View
                    } else {
                        Redraw::None
                    }
                }
            });
        }
        if self.confirm_delete.is_some() {
            let msg = match key.key {
                Key::Enter => Msg::ConfirmDelete,
                Key::Escape => Msg::Dismiss,
                _ => return Some(Redraw::None),
            };
            return Some(self.update(msg, cx));
        }
        if self
            .file_ops
            .as_ref()
            .is_some_and(|running| !running.hidden)
        {
            return match key.key {
                Key::Escape => Some(self.update(Msg::OpsHide, cx)),
                _ => Some(Redraw::None),
            };
        }
        if self.confirm_run.is_some() {
            let msg = match key.key {
                Key::Enter => Msg::Run,
                Key::Escape => Msg::Dismiss,
                _ => return Some(Redraw::None),
            };
            return Some(self.update(msg, cx));
        }
        if let Some(rename) = &mut self.rename {
            let result = match key.key {
                Key::Escape => {
                    self.rename = None;
                    Ok(())
                }
                Key::Enter => self.finish_rename(),
                _ => match edit_key(&mut rename.edit, key) {
                    EditKey::Edited | EditKey::Moved => Ok(()),
                    EditKey::Ignored => return Some(Redraw::None),
                },
            };
            return Some(self.report(result.map(|()| Redraw::View)));
        }
        None
    }

    fn move_selection(&mut self, up: bool) -> Redraw {
        let mut visible = self
            .entries
            .iter()
            .filter(|entry| !self.collapsed[usize::from(!entry.directory)]);
        let mut previous = None;
        let mut next = None;
        for entry in &mut visible {
            if self.selected.as_ref() == Some(&entry.path) {
                next = if up {
                    previous.or(Some(entry))
                } else {
                    visible.next().or(Some(entry))
                };
                break;
            }
            previous = Some(entry);
        }
        if let Some(entry) = next.or_else(|| {
            self.entries
                .iter()
                .find(|e| !self.collapsed[usize::from(!e.directory)])
        }) {
            self.selected = Some(entry.path.clone());
            self.reveal = self.selected.clone();
            return Redraw::View;
        }
        Redraw::None
    }

    fn shortcut(&self, key: &KeyEvent) -> Option<Msg> {
        let modifiers = key.modifiers;
        let selected = self.selected.clone();
        let action = Msg::Action;
        if self.desktop.is_none()
            && let Some(next) = self.tabs.switch_key(key)
        {
            return Some(Msg::Tab(next));
        }
        // Letters and digits match by the layout's character (Ctrl+Z is the
        // key marked Z on QWERTZ too), other keys by their position.
        let letter = key.shortcut.filter(char::is_ascii_alphanumeric);
        if let Some(letter) = letter
            && modifiers.ctrl
            && !modifiers.alt
        {
            return match (letter, modifiers.shift) {
                ('t', false) if self.desktop.is_none() => Some(Msg::NewTab(None)),
                ('w', false) => Some(Msg::CloseTab(self.tabs.active())),
                (digit @ '1'..='9', false) if self.desktop.is_none() && !self.tabs.is_empty() => {
                    let target = if digit == '9' && self.tabs.len() >= 9 {
                        self.tabs.len() - 1
                    } else {
                        usize::from(digit as u8 - b'1')
                    };
                    (target < self.tabs.len()).then_some(Msg::Tab(target))
                }
                ('h', false) => Some(Msg::ShowHidden),
                ('n', true) => Some(Msg::New(NewItem::Folder)),
                ('c', true) => Some(action(Action::CopyPath(
                    selected.unwrap_or_else(|| self.path().into()),
                ))),
                ('c', false) => Some(action(Action::Copy(selected?))),
                ('x', false) => Some(action(Action::Cut(selected?))),
                ('v', false) => Some(action(Action::Paste)),
                _ => None,
            };
        }
        match (key.key, modifiers.ctrl, modifiers.shift, modifiers.alt) {
            (Key::Escape, ..) => Some(Msg::Dismiss),
            (Key::Backspace, false, false, false) if self.desktop.is_none() => {
                Some(Msg::Go(self.path().parent()?.into()))
            }
            (Key::Enter, false, false, true) => Some(action(Action::Properties(
                selected.unwrap_or_else(|| self.path().into()),
            ))),
            (Key::Enter, false, false, false) if !self.in_trash() => Some(Msg::Open(selected?)),
            (Key::Raw(KEY_F2), false, false, false) if !self.in_trash() => {
                Some(action(Action::Rename(selected?)))
            }
            (Key::Delete, false, false, false) if !self.in_trash() => {
                Some(action(Action::Trash(selected?)))
            }
            _ => None,
        }
    }
}

impl App for Lattice {
    /// An inline rename takes composed input and the emoji picker.
    fn text_entry(&self, _surface: SurfaceId) -> Option<crystal_ui::TextEntry> {
        let rename = self.rename.as_ref()?;
        Some(crystal_ui::TextEntry {
            surrounding: Some((
                rename.edit.text.clone(),
                rename.edit.selection.end as u32,
                rename.edit.selection.start as u32,
            )),
            ..crystal_ui::TextEntry::default()
        })
    }

    type Msg = Msg;

    fn on_config(&mut self, config: &Settings, _: &mut UpdateCx) -> Redraw {
        self.sync_config(config)
    }

    fn init(&mut self, _: &mut UpdateCx) -> Redraw {
        Redraw::View
    }

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        if self.desktop.is_some() {
            self.desktop_view(cx)
        } else {
            self.content(cx)
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        self.now = Instant::now();
        if let Msg::Scroll(offset) = msg
            && !self.scroll_to(offset)
        {
            return Redraw::None;
        }
        let result = self.handle(msg, cx);
        // Scrolling, resizing, and collapsing move what is on screen.
        self.queue_thumbnails(false);
        self.report(result)
    }

    fn on_configure(
        &mut self,
        _: SurfaceId,
        size: crystal_ui::geom::Size,
        _: crystal_ui::geom::Scale,
        _: &crystal_ui::text::TextEngine,
        _: &mut UpdateCx,
    ) -> Redraw {
        self.viewport = size;
        if self.desktop.is_none() {
            self.breakpoint = Breakpoint::from_logical_width(size.width);
            // `--open-context-menu` waits for the first size, so the menu
            // takes the window's form (an action sheet on a phone).
            if std::mem::take(&mut self.open_menu) {
                self.menu = Some(MenuState::new(
                    self.menu_spec(Target::Background),
                    self.breakpoint,
                    MenuAnchor::Point(Point::new(208.0, 84.0)),
                    self.now,
                    self.motion,
                ));
            }
        }
        self.queue_thumbnails(false);
        Redraw::View
    }

    fn on_drag_enter(
        &mut self,
        _: SurfaceId,
        point: Point,
        mime_types: &[String],
        source_actions: u32,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if !mime_types.iter().any(|m| m == dnd::MIME_URI_LIST) {
            self.drag_accepts_uri = false;
            self.drop_target = None;
            cx.accept_drag(None, dnd::action::NONE, dnd::action::NONE);
            return Redraw::None;
        }
        self.drag_accepts_uri = true;
        self.drag_source_actions = source_actions;
        if self.desktop.is_none() {
            self.drop_target = Some(self.hit_drop_target(point, cx.drag_path()));
        }
        self.send_drag_acceptance(cx);
        Redraw::View
    }

    fn on_drag_motion(&mut self, _: SurfaceId, point: Point, cx: &mut UpdateCx) -> Redraw {
        if !self.drag_accepts_uri {
            return Redraw::None;
        }
        self.send_drag_acceptance(cx);
        if self.desktop.is_some() {
            return Redraw::None;
        }
        let next = Some(self.hit_drop_target(point, cx.drag_path()));
        if next != self.drop_target {
            self.drop_target = next;
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn on_drag_leave(&mut self, _: SurfaceId, _: &mut UpdateCx) -> Redraw {
        self.drag_accepts_uri = false;
        self.drag_source_actions = 0;
        if self.drop_target.take().is_some() {
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn on_drop(
        &mut self,
        _: SurfaceId,
        point: Point,
        action: u32,
        paths: Vec<PathBuf>,
        cx: &mut UpdateCx,
    ) -> Redraw {
        self.drag_accepts_uri = false;
        self.drag_source_actions = 0;
        let target = self.drop_target.take();
        if paths.is_empty() {
            return Redraw::View;
        }
        let result = if self.desktop.is_some() {
            self.desktop_drop(point, action, &paths)
        } else {
            let target = target.unwrap_or_else(|| self.hit_drop_target(point, cx.drag_path()));
            self.window_drop(target, action, &paths)
        };
        self.report(result.map(|()| Redraw::View))
    }

    fn on_drag_finished(&mut self, cancelled: bool, action: u32, _: &mut UpdateCx) -> Redraw {
        self.drag_origin = None;
        if let Some(desk) = self.desktop.as_mut() {
            desk.clear_drag();
        }
        if !cancelled && action == dnd::action::MOVE {
            let result = self.reload().map(|()| Redraw::View);
            return self.report(result);
        }
        Redraw::None
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::new();
        if let Some(volumes) = &self.volumes {
            for (id, fd) in volumes.sources() {
                sources.push(Source::new(id, fd));
            }
        }
        if let Some(fd) = self.thumbs.as_ref().and_then(thumbs::Thumbs::as_fd) {
            sources.push(Source::new(THUMB_SOURCE, fd));
        }
        if let Some(CompressDialog::Running { job, .. }) = &self.compress {
            sources.push(Source::new(COMPRESS_SOURCE, job.as_fd()));
        }
        if let Some(running) = &self.file_ops {
            sources.push(Source::new(OPS_SOURCE, running.job.as_fd()));
        }
        if let Some(pending) = &self.listing {
            sources.push(Source::new(LIST_SOURCE, pending.as_fd()));
        }
        if let Some(watch) = self.desktop.as_ref().and_then(|d| d.logo_watch.as_ref()) {
            sources.push(Source::new(LOGO_CACHE_SOURCE, watch.as_fd()));
        }
        if let Some(watch) = &self.watch {
            sources.push(Source::new(WATCH_SOURCE, watch.as_fd()));
        }
        for (i, (_, fd)) in self.children.iter().enumerate() {
            sources.push(Source::new(FIRST_CHILD_SOURCE + i as u32, fd.as_fd()));
        }
        sources
    }

    fn on_source(&mut self, id: u32, _: &mut UpdateCx) -> Redraw {
        match id {
            THUMB_SOURCE => {
                if self.thumbs.as_mut().is_some_and(thumbs::Thumbs::ready) {
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            volumes::BUS_SOURCE | volumes::UEVENT_SOURCE | volumes::JOB_SOURCE => {
                let Some(volumes) = &mut self.volumes else {
                    return Redraw::None;
                };
                let (changed, result) = volumes.ready(id);
                if let Some(result) = result {
                    self.volume_done(result);
                    return Redraw::View;
                }
                if changed { Redraw::View } else { Redraw::None }
            }
            COMPRESS_SOURCE => self.on_compress_source(),
            OPS_SOURCE => self.on_ops_source(),
            LIST_SOURCE => self.on_list_source(),
            LOGO_CACHE_SOURCE => {
                if let Some(watch) = self.desktop.as_mut().and_then(|d| d.logo_watch.as_mut())
                    && watch.changed().unwrap_or(false)
                {
                    self.refresh_desktop_programs(true);
                    return Redraw::View;
                }
                Redraw::None
            }
            WATCH_SOURCE => self.on_watch_source(),
            _ => {
                // Several descriptors can be returned in the same poll batch.
                self.children
                    .retain_mut(|(child, _)| !matches!(child.try_wait(), Ok(Some(_))));
                Redraw::None
            }
        }
    }

    fn on_protocol(&mut self, opcode: u16, body: &[u8], cx: &mut UpdateCx) -> Redraw {
        if self.desktop.is_some() {
            if opcode == desktop::SHELL_EVT_STATE {
                let result = self.desktop_state(body, cx);
                return self.report(result);
            }
            if opcode == desktop::SHELL_EVT_WALLPAPER_LUMA {
                let result = self.desktop_wallpaper_luma(body);
                return self.report(result);
            }
        }
        Redraw::None
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.drawer
            .next_deadline(self.now, self.motion)
            .into_iter()
            .chain(
                self.menu
                    .as_ref()
                    .and_then(|menu| menu.next_deadline(self.motion)),
            )
            .min()
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        self.now = now;
        if let Some(menu) = &mut self.menu {
            menu.advance(now, self.motion);
        }
        Redraw::View
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        let modifiers = key.modifiers;
        if modifiers.super_key || !key.pressed {
            return None;
        }
        self.now = Instant::now();
        if let Some(redraw) = self.overlay_key(key, cx) {
            return Some(redraw);
        }
        if !modifiers.ctrl && !modifiers.alt && matches!(key.key, Key::Up | Key::Down) {
            return Some(self.move_selection(key.key == Key::Up));
        }
        let msg = self.shortcut(key)?;
        Some(self.update(msg, cx))
    }
}

impl Drop for Lattice {
    fn drop(&mut self) {
        if !self.children.is_empty() {
            let children = std::mem::take(&mut self.children);
            // A launched app is independent of the file manager.
            for (mut child, _) in children {
                let _ = child.try_wait();
            }
        }
    }
}

fn main() -> io::Result<()> {
    let home = match crystal_sys::dirs::home() {
        Some(home) => home,
        None => std::env::current_dir()?,
    };
    let trash = data_home()?.join("Trash/files");
    fs::create_dir_all(&trash)?;
    let mut initial = None;
    let mut open_menu = false;
    let mut desktop = false;
    let mut run = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--run" {
            // Opens the program's folder and runs it, asking first if needed.
            let path = fs::canonicalize(args.next().ok_or(io::ErrorKind::InvalidInput)?)?;
            initial = path.parent().map(Path::to_path_buf);
            run = Some(path);
        } else if arg == "--open-context-menu" {
            open_menu = true;
        } else if arg == "--no-animations" {
            // Read by the runner (`crystal_ui::config::animations_disabled`).
        } else if arg == "--desktop" {
            desktop = true;
        } else if initial.is_none() {
            initial = Some(parse_launch_path(&arg));
        } else {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    let user_dirs = userdirs::load(&home);
    let initial = if desktop {
        initial.unwrap_or_else(|| {
            user_dirs
                .iter()
                .find(|(dir, _)| *dir == UserDir::Desktop)
                .map_or_else(|| home.join("Desktop"), |(_, path)| path.clone())
        })
    } else {
        let resolved = fs::canonicalize(initial.unwrap_or_else(|| home.clone()))?;
        if resolved.is_dir() {
            resolved
        } else {
            resolved
                .parent()
                .map_or(resolved.clone(), Path::to_path_buf)
        }
    };
    let (config, _) = Settings::open().map_err(io::Error::other)?;
    let now = Instant::now();
    let home = fs::canonicalize(&home).unwrap_or(home);
    let mut app = Lattice {
        home,
        trash,
        user_dirs,
        tabs: TabSet::new(TabState::new(initial), MAX_TABS),
        entries: Vec::new(),
        selected: None,
        layout: Layout::Grid,
        sort_by: SortBy::Name,
        show_hidden: config.current().show_hidden_files(),
        collapsed: [false; 2],
        watch: None,
        watching_parent: false,
        pins: Vec::new(),
        clipboard: None,
        rename: None,
        reveal: None,
        scroll: 0.0,
        viewport: Size::new(900.0, 560.0),
        drag_origin: None,
        drag_accepts_uri: false,
        drag_source_actions: 0,
        drop_target: None,
        menu: None,
        dialog: None,
        confirm_run: None,
        compress: None,
        drawer: Drawer::default(),
        breakpoint: Breakpoint::Desktop,
        motion: config.motion_policy(),
        now,
        status: None,
        children: Vec::new(),
        open_menu,
        desktop: desktop.then(desktop::Desktop::new),
        config,
        volumes: (!desktop).then(volumes::Volumes::open),
        server: None,
        notice: None,
        thumbs: (!desktop).then(thumbs::Thumbs::default),
        file_ops: None,
        queued_ops: std::collections::VecDeque::new(),
        confirm_delete: None,
        listing: None,
    };
    if desktop {
        let dir = app.path().to_path_buf();
        if let Some(desk) = app.desktop.as_mut() {
            desk.load_layout(&dir);
        }
        if let Err(error) = app.enter_tab()
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        return desktop::run(app);
    }
    app.enter_tab()?;
    if let Some(path) = run {
        app.selected = Some(path.clone());
        app.reveal = Some(path.clone());
        app.open(path)?;
    }
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Lattice", "crystal.lattice", (900, 560)),
        crystal_ui::RunOptions {
            config: Some(app.config.clone()),
            ..crystal_ui::RunOptions::default()
        },
        app,
    )
}

/// Converts a CLI path or `file://` URI (e.g. from `xdg-open %U` or Java's
/// `Desktop.open`) into a local filesystem path.
/// One line of a hidden file operation's progress.
fn ops_summary(snapshot: &ops::Snapshot) -> String {
    let percent = (snapshot.fraction() * 100.0).round() as u32;
    format!("{}\u{2026} {percent}%", snapshot.verb)
}

fn parse_launch_path(arg: &std::ffi::OsStr) -> PathBuf {
    let Some(uri) = arg.to_str() else {
        return PathBuf::from(arg);
    };
    let Some(rest) = uri
        .strip_prefix("file://localhost/")
        .map(|tail| format!("/{tail}"))
        .or_else(|| uri.strip_prefix("file:///").map(|tail| format!("/{tail}")))
    else {
        return PathBuf::from(arg);
    };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    fs::path_from_bytes(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_ui::event::Modifiers;

    /// Waits for the file-operation worker and everything queued behind it.
    fn finish_ops(app: &mut Lattice) {
        while let Some(running) = &app.file_ops {
            let mut fds = [crystal_sys::poll::PollFd::readable(running.job.as_fd())];
            crystal_sys::poll::wait(&mut fds, Some(std::time::Duration::from_secs(10))).unwrap();
            app.on_ops_source();
        }
    }

    fn test_lattice(root: &Path) -> Lattice {
        let home = root.join("home");
        let trash = root.join("trash");
        let cfg_path = root.join("config.json");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&trash).unwrap();
        let (config, _) = Settings::open_at(cfg_path).unwrap();
        let mut app = Lattice {
            home: home.clone(),
            trash,
            user_dirs: Vec::new(),
            tabs: TabSet::new(TabState::new(home), MAX_TABS),
            entries: Vec::new(),
            selected: None,
            layout: Layout::Grid,
            sort_by: SortBy::Name,
            show_hidden: false,
            collapsed: [false; 2],
            watch: None,
            watching_parent: false,
            pins: Vec::new(),
            clipboard: None,
            rename: None,
            reveal: None,
            scroll: 0.0,
            viewport: Size::new(900.0, 560.0),
            drag_origin: None,
            drag_accepts_uri: false,
            drag_source_actions: 0,
            drop_target: None,
            menu: None,
            dialog: None,
            confirm_run: None,
            compress: None,
            drawer: Drawer::default(),
            breakpoint: Breakpoint::Desktop,
            motion: MotionPolicy::default(),
            now: Instant::now(),
            status: None,
            children: Vec::new(),
            open_menu: false,
            desktop: None,
            config,
            volumes: None,
            server: None,
            notice: None,
            thumbs: None,
            file_ops: None,
            queued_ops: std::collections::VecDeque::new(),
            confirm_delete: None,
            listing: None,
        };
        app.enter_tab().unwrap();
        app
    }

    #[test]
    fn dropping_on_a_desktop_folder_moves_into_it() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-desk-into-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut app = test_lattice(&root);
        let home = app.home.clone();
        fs::write(home.join("a"), b"").unwrap();
        fs::create_dir(home.join("box")).unwrap();
        app.reload().unwrap();
        app.desktop = Some(desktop::Desktop::for_test((1280, 720)));
        // Medium cells are 96px, Trash first, so grid icon `i` is centred
        // at (56, 104 + 96 * i + 48).
        let centre = |app: &Lattice, name: &str| {
            let index = app.desktop_slot(&home.join(name)).unwrap().0;
            Point::new(56.0, 152.0 + 96.0 * index as f32)
        };
        // The folder dropped on itself stays put.
        let at = centre(&app, "box");
        app.desktop_drop(at, dnd::action::MOVE, &[home.join("box")])
            .unwrap();
        finish_ops(&mut app);
        assert!(home.join("box").is_dir());
        let at = centre(&app, "box");
        app.desktop_drop(at, dnd::action::MOVE, &[home.join("a")])
            .unwrap();
        finish_ops(&mut app);
        assert!(!home.join("a").exists());
        assert!(home.join("box/a").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dropping_a_desktop_icon_on_another_reorders_the_grid() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-desk-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut app = test_lattice(&root);
        let home = app.home.clone();
        for name in ["a", "b", "c", "d"] {
            fs::write(home.join(name), b"").unwrap();
        }
        app.reload().unwrap();
        // 1280×720 at Medium (96px cells): Trash, a, b, c, d down column one.
        app.desktop = Some(desktop::Desktop::for_test((1280, 720)));
        assert!(!app.config.current().desktop_snap_to_grid);
        let slot = |app: &Lattice, name: &str| app.desktop_slot(&home.join(name)).unwrap().0;

        // Free mode: dropping "a" on c's cell puts it there; b and c shift up.
        app.desktop_drop(
            Point::new(56.0, 296.0 + 48.0),
            dnd::action::MOVE,
            &[home.join("a")],
        )
        .unwrap();
        finish_ops(&mut app);
        assert_eq!(
            ["b", "c", "a", "d"].map(|name| slot(&app, name)),
            [0, 1, 2, 3]
        );
        assert!(app.desktop.as_ref().unwrap().custom);

        // Dropping on empty space places the icon freely, out of the grid.
        app.desktop_drop(
            Point::new(600.0, 300.0),
            dnd::action::MOVE,
            &[home.join("d")],
        )
        .unwrap();
        finish_ops(&mut app);
        let desk = app.desktop.as_ref().unwrap();
        assert!(desk.placed(&home.join("d")));
        assert!(!desk.placed(&home.join("a")));

        // Grid icons offer Move earlier / later; free ones do not.
        let labels = |app: &Lattice, name: &str| -> Vec<String> {
            app.menu_spec(Target::Item(home.join(name)))
                .items
                .iter()
                .filter_map(|item| match item {
                    crystal_ui::widgets::MenuItem::Action(action) => Some(action.label.clone()),
                    _ => None,
                })
                .collect()
        };
        assert!(
            labels(&app, "a")
                .iter()
                .any(|label| label == "Move earlier")
        );
        assert!(
            !labels(&app, "d")
                .iter()
                .any(|label| label.starts_with("Move "))
        );
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.update(
            Msg::Desktop(desktop::Action::Step(home.join("a"), -1)),
            &mut cx,
        );
        assert_eq!(slot(&app, "a"), 1);

        // A file dragged back onto a grid icon rejoins the grid.
        app.desktop_drop(
            Point::new(56.0, 104.0 + 48.0),
            dnd::action::MOVE,
            &[home.join("d")],
        )
        .unwrap();
        finish_ops(&mut app);
        assert!(!app.desktop.as_ref().unwrap().placed(&home.join("d")));
        assert_eq!(slot(&app, "d"), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tabs_preserve_per_tab_state_and_support_keyboard_switching() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-tabs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir_a = root.join("home/alpha");
        let dir_b = root.join("home/beta");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        let file_a = dir_a.join("one.txt");
        fs::write(&file_a, b"1").unwrap();

        let mut app = test_lattice(&root);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        // Open dir_a in tab 2 and dir_b in tab 3.
        app.update(Msg::NewTab(Some(dir_a.clone())), &mut cx);
        app.update(Msg::Select(Some(file_a.clone())), &mut cx);
        app.update(Msg::Scroll(42.0), &mut cx);
        app.update(Msg::Group(0), &mut cx);
        app.update(Msg::NewTab(Some(dir_b.clone())), &mut cx);
        assert_eq!(app.tabs.len(), 3);
        assert_eq!(app.tabs.active(), 2);
        assert_eq!(app.path(), dir_b);

        // Ctrl+Shift+Tab goes back to tab 1 (dir_a) and restores its scroll, selection, and collapsed state.
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        };
        app.on_key(
            SurfaceId::PRIMARY,
            &KeyEvent::new(15, true, ctrl_shift),
            &mut cx,
        );
        assert_eq!(app.tabs.active(), 1);
        assert_eq!(app.path(), dir_a);
        assert_eq!(app.selected, Some(file_a));
        assert_eq!(app.scroll, 42.0);
        assert_eq!(app.collapsed, [true, false]);

        // Ctrl+1 jumps to first tab (home), Ctrl+Tab advances to tab 1.
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        app.on_key(SurfaceId::PRIMARY, &KeyEvent::new(2, true, ctrl), &mut cx);
        assert_eq!(app.tabs.active(), 0);
        app.on_key(SurfaceId::PRIMARY, &KeyEvent::new(15, true, ctrl), &mut cx);
        assert_eq!(app.tabs.active(), 1);

        // Ctrl+W closes active tab.
        app.on_key(SurfaceId::PRIMARY, &KeyEvent::new(17, true, ctrl), &mut cx);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tabs.active(), 1);
        assert_eq!(app.path(), dir_b);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn drag_and_drop_moves_and_copies_files_and_folders_across_targets() {
        let root = std::env::temp_dir().join(format!("crystal-lattice-dnd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src_dir = root.join("external");
        let dst_dir = root.join("home/dest");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let file = src_dir.join("hello.txt");
        let folder = src_dir.join("bundle");
        fs::create_dir_all(&folder).unwrap();
        fs::write(&file, b"hi").unwrap();
        fs::write(folder.join("nested.txt"), b"inside").unwrap();

        let mut app = test_lattice(&root);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        // Drag enter over empty background accepts text/uri-list with MOVE preferred by default.
        app.on_drag_enter(
            SurfaceId::PRIMARY,
            Point::new(500.0, 400.0),
            &[dnd::MIME_URI_LIST.to_owned()],
            dnd::action::COPY | dnd::action::MOVE,
            &mut cx,
        );
        assert_eq!(app.drop_target, Some(DropTarget::CurrentDir));
        assert_eq!(
            cx.drag_acceptances(),
            vec![(
                Some(dnd::MIME_URI_LIST),
                dnd::action::COPY | dnd::action::MOVE,
                dnd::action::MOVE
            )]
        );

        // Drop with COPY copies the file into current dir (home).
        app.on_drop(
            SurfaceId::PRIMARY,
            Point::new(500.0, 400.0),
            dnd::action::COPY,
            vec![file.clone()],
            &mut cx,
        );
        finish_ops(&mut app);
        assert!(file.exists());
        assert_eq!(fs::read(app.home.join("hello.txt")).unwrap(), b"hi");

        // Open dest in tab 1 and drop the folder onto tab 1 with MOVE.
        app.update(Msg::NewTab(Some(dst_dir.clone())), &mut cx);
        app.update(Msg::Tab(0), &mut cx);
        app.drop_target = Some(DropTarget::Tab(1));
        app.on_drop(
            SurfaceId::PRIMARY,
            Point::new(100.0, 20.0),
            dnd::action::MOVE,
            vec![folder.clone()],
            &mut cx,
        );
        finish_ops(&mut app);
        assert!(!folder.exists());
        assert_eq!(
            fs::read(dst_dir.join("bundle/nested.txt")).unwrap(),
            b"inside"
        );

        // A folder dropped into itself or a folder inside it stays put,
        // whether moved or copied.
        let bundle = dst_dir.join("bundle");
        let inner = bundle.join("inner");
        fs::create_dir_all(&inner).unwrap();
        for (target, action) in [
            (bundle.clone(), dnd::action::MOVE),
            (bundle.clone(), dnd::action::COPY),
            (inner.clone(), dnd::action::MOVE),
            (inner.clone(), dnd::action::COPY),
        ] {
            app.drop_target = Some(DropTarget::Folder(target));
            app.on_drop(
                SurfaceId::PRIMARY,
                Point::new(500.0, 400.0),
                action,
                vec![bundle.clone()],
                &mut cx,
            );
            finish_ops(&mut app);
        }
        let mut names = fs::read_dir(&bundle)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["inner", "nested.txt"]);
        assert_eq!(fs::read_dir(&inner).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_forever_and_empty_trash_ask_first() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-delete-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut app = test_lattice(&root);
        let trash = root.join("data/Trash");
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(trash.join("info")).unwrap();
        let item = trash.join("files/old.txt");
        fs::write(&item, b"old").unwrap();
        fs::write(
            trash.join("info/old.txt.trashinfo"),
            b"[Trash Info]\nPath=/x\n",
        )
        .unwrap();
        app.trash = trash.join("files");
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.update(Msg::Go(app.trash.clone()), &mut cx);
        // Asked, then cancelled: nothing goes.
        app.update(Msg::Action(Action::Delete(item.clone())), &mut cx);
        assert_eq!(app.confirm_delete, Some(ConfirmDelete::Item(item.clone())));
        app.update(Msg::Dismiss, &mut cx);
        assert!(app.confirm_delete.is_none() && app.file_ops.is_none());
        assert!(item.exists());
        app.update(Msg::Action(Action::EmptyTrash), &mut cx);
        assert_eq!(app.confirm_delete, Some(ConfirmDelete::EmptyTrash));
        app.update(Msg::Dismiss, &mut cx);
        assert!(item.exists());
        // Confirmed: the item and its record go, on the worker.
        app.update(Msg::Action(Action::Delete(item.clone())), &mut cx);
        app.update(Msg::ConfirmDelete, &mut cx);
        finish_ops(&mut app);
        assert!(!item.exists());
        assert!(!trash.join("info/old.txt.trashinfo").exists());
        assert!(app.entries.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_slow_listing_arrives_through_the_poll_set() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-slow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut app = test_lattice(&root);
        fs::write(app.home.join("late.txt"), b"").unwrap();
        // As if the wait ran out: the listing is left pending.
        app.entries.clear();
        app.listing = Some(listing::start(app.home.clone(), false, None, true, true).unwrap());
        let pending = app.listing.as_ref().unwrap();
        let mut fds = [crystal_sys::poll::PollFd::readable(pending.as_fd())];
        crystal_sys::poll::wait(&mut fds, Some(std::time::Duration::from_secs(10))).unwrap();
        assert_eq!(app.on_list_source(), Redraw::View);
        assert!(app.listing.is_none());
        assert_eq!(app.entries.len(), 1);
        assert!(app.watch.is_some());
        // A folder that cannot be read leaves the window where it was.
        let before = app.path().to_path_buf();
        assert!(app.navigate(root.join("missing"), false).is_err());
        assert_eq!(app.path(), before);
        assert!(app.navigate(root.join("missing"), true).is_err());
        assert_eq!(app.tabs.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_file_uris_and_plain_paths() {
        use std::ffi::OsStr;
        assert_eq!(
            parse_launch_path(OsStr::new("file:///home/user/.minecraft/resourcepacks")),
            PathBuf::from("/home/user/.minecraft/resourcepacks")
        );
        assert_eq!(
            parse_launch_path(OsStr::new("file://localhost/home/user/My%20Packs")),
            PathBuf::from("/home/user/My Packs")
        );
        assert_eq!(
            parse_launch_path(OsStr::new("/home/user/plain")),
            PathBuf::from("/home/user/plain")
        );
    }
}
