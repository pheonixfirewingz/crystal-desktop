mod desktop;
mod files;
mod menus;
mod view;
mod zip;

use crystal_sys::{
    fd::{AsFd, OwnedFd},
    fs,
    watch::DirectoryWatcher,
};
use crystal_ui::{
    App, Breakpoint, Redraw, Source, SourceSet, SurfaceId, SurfaceSpec, UpdateCx, ViewCx,
    anim::MotionPolicy,
    event::{Key, KeyEvent},
    geom::Point,
    runner::{self, Launch},
    tree::Node,
    userdirs::{self, UserDir},
    widgets::{Dialog, Drawer, InlineRename, MenuAnchor, MenuEvent, MenuResult, MenuState},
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
const COMPRESS_SOURCE: u32 = u32::MAX - 1;
const LOGO_CACHE_SOURCE: u32 = u32::MAX - 2;

enum CompressDialog {
    Setup {
        source: PathBuf,
        parent: PathBuf,
        edit: InlineRename,
        error: Option<String>,
    },
    Running {
        job: zip::Job,
        snapshot: zip::Snapshot,
    },
    Finished {
        destination: PathBuf,
        size: u64,
        skipped: usize,
    },
    Failed {
        name: String,
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum Msg {
    Go(PathBuf),
    Open(PathBuf),
    /// Confirms the first run of the program in `confirm_run`.
    Run,
    CompressStart,
    CompressCancel,
    Select(Option<PathBuf>),
    NewTab(Option<PathBuf>),
    Tab(usize),
    CloseTab(usize),
    New(bool),
    Group(usize),
    Scroll(f32),
    Grid(bool),
    Sort(bool),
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
    Cut(PathBuf, bool),
    Paste,
    Rename(PathBuf),
    Trash(PathBuf),
    Restore(PathBuf),
    Delete(PathBuf),
    EmptyTrash,
    Zip(PathBuf),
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
    tabs: Vec<PathBuf>,
    active: usize,
    entries: Vec<Entry>,
    selected: Option<PathBuf>,
    grid: bool,
    sort_date: bool,
    show_hidden: bool,
    collapsed: [bool; 2],
    watch: Option<DirectoryWatcher>,
    watching_parent: bool,
    pins: Vec<PathBuf>,
    clipboard: Option<(PathBuf, bool)>,
    rename: Option<(PathBuf, InlineRename)>,
    reveal: Option<PathBuf>,
    scroll: f32,
    menu: Option<MenuState<Msg>>,
    dialog: Option<Dialog>,
    /// A program waiting for its first-run confirmation, and its runner.
    confirm_run: Option<(PathBuf, String)>,
    /// Interactive ZIP compression dialog and background job.
    compress: Option<CompressDialog>,
    drawer: Drawer,
    breakpoint: Breakpoint,
    motion: MotionPolicy,
    no_animations: bool,
    now: Instant,
    status: Option<String>,
    children: Vec<(Child, OwnedFd)>,
    open_menu: bool,
    desktop: Option<desktop::Desktop>,
    config: crystal_config::ConfigStore,
    config_watch: crystal_config::ConfigWatcher,
}

impl Lattice {
    fn apply_motion(&mut self, cx: &mut UpdateCx) {
        self.motion.animations = self.config.current().motion_enabled() && !self.no_animations;
        cx.set_motion_policy(self.motion);
        cx.apply_accessibility(self.config.current());
    }

    fn path(&self) -> &Path {
        &self.tabs[self.active]
    }

    fn in_trash(&self) -> bool {
        self.path() == self.trash
    }

    fn reload(&mut self) -> io::Result<()> {
        // User directories live in home: re-read them when it changes, so a
        // new ~/Music shows up in Places.
        if self.path() == self.home {
            self.user_dirs = userdirs::load(&self.home);
        }
        self.entries = files::read_entries(self.path(), self.show_hidden || self.in_trash())?;
        if self.sort_date {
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
        Ok(())
    }

    fn navigate(&mut self, path: PathBuf, tab: bool) -> io::Result<()> {
        if !fs::metadata(&path)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        if tab {
            if self.tabs.len() >= MAX_TABS {
                return Ok(());
            }
            self.tabs.push(path);
            self.active = self.tabs.len() - 1;
        } else {
            self.tabs[self.active] = path;
        }
        self.enter_tab()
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
        self.arm_watch();
        self.selected = None;
        self.reveal = None;
        self.scroll = 0.0;
        self.entries.clear();
        self.drawer.set_open(false, self.now, self.motion);
        self.reload()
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
            if files::is_directory(path) {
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
            Some(Launch::Confirm(runner)) => {
                self.menu = None;
                self.confirm_run = Some((path, runner));
                return Ok(());
            }
            None => {}
        }
        let opener = std::env::var("CRYSTAL_FILE_OPENER").unwrap_or_else(|_| "xdg-open".into());
        self.spawn(&opener, &path)
    }

    fn confirm_run(&mut self) -> io::Result<()> {
        let Some((path, _)) = self.confirm_run.take() else {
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
        self.rename = Some((path, InlineRename::new(name, stem)));
        Ok(())
    }

    fn finish_rename(&mut self) -> io::Result<()> {
        let Some((path, edit)) = &self.rename else {
            return Ok(());
        };
        files::validate_filename(&edit.text)?;
        let destination = path.with_file_name(&edit.text);
        if &destination != path {
            fs::rename_noreplace(path, &destination)?;
            self.rename = None;
            self.selected = Some(destination);
            self.reload()?;
        }
        self.rename = None;
        self.reveal = self.selected.clone();
        Ok(())
    }

    fn action(&mut self, action: Action, cx: &mut UpdateCx) -> io::Result<()> {
        match action {
            Action::Open(path) => self.open(path),
            Action::Launch(program, path) => self.spawn(program, &path),
            Action::Cut(path, cut) => {
                self.clipboard = Some((path, cut));
                Ok(())
            }
            Action::Paste => {
                if self.in_trash() {
                    return Ok(());
                }
                if let Some((source, cut)) = self.clipboard.as_ref() {
                    let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
                    let destination = unique_destination(self.path(), name);
                    if *cut {
                        files::move_path(source, &destination)?;
                        self.clipboard = None;
                    } else {
                        files::copy_item(source, &destination)?;
                    }
                    self.reload()?;
                    self.selected = Some(destination.clone());
                    self.reveal = Some(destination);
                }
                Ok(())
            }
            Action::Rename(path) => self.begin_rename(path),
            Action::Trash(path) => {
                files::move_to_trash_at(&path, &data_home()?)?;
                self.reload()
            }
            Action::Restore(path) => {
                files::restore(&path)?;
                self.reload()
            }
            Action::Delete(path) => {
                files::delete_forever(&path)?;
                self.reload()
            }
            Action::EmptyTrash => {
                for item in fs::read_dir(&self.trash)? {
                    files::delete_forever(&item?.path())?;
                }
                self.reload()
            }
            Action::Zip(path) => self.begin_compress(path),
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
                self.dialog = Some(view::properties(&path, path.parent() == Some(&self.trash))?);
                Ok(())
            }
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
        let name = zip::default_archive_name(&path)?;
        let stem = name.strip_suffix(".zip").map_or(name.len(), str::len);
        self.menu = None;
        self.dialog = None;
        self.confirm_run = None;
        self.rename = None;
        self.compress = Some(CompressDialog::Setup {
            source: path,
            parent,
            edit: InlineRename::new(name, stem),
            error: None,
        });
        Ok(())
    }

    fn start_compress(&mut self) -> io::Result<()> {
        let Some(CompressDialog::Setup {
            source,
            parent,
            edit,
            error,
        }) = &mut self.compress
        else {
            return Ok(());
        };
        if let Err(err) = files::validate_filename(&edit.text) {
            *error = Some(err.to_string());
            return Ok(());
        }
        let mut filename = edit.text.clone();
        if !filename.to_ascii_lowercase().ends_with(".zip") {
            filename.push_str(".zip");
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
        match zip::start(source.clone(), destination) {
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
            Msg::Go(path) => self.navigate(path, false)?,
            Msg::Open(path) => self.open(path)?,
            Msg::Run => self.confirm_run()?,
            Msg::CompressStart => self.start_compress()?,
            Msg::CompressCancel => self.cancel_compress(),
            Msg::Select(path) => self.selected = path.filter(|p| p.parent() == Some(self.path())),
            Msg::NewTab(path) => self.navigate(path.unwrap_or_else(|| self.path().into()), true)?,
            Msg::Tab(index) => {
                self.active = index;
                self.enter_tab()?;
            }
            Msg::CloseTab(index) if self.tabs.len() > 1 => {
                self.tabs.remove(index);
                self.active = self
                    .active
                    .saturating_sub(usize::from(index < self.active))
                    .min(self.tabs.len() - 1);
                self.enter_tab()?;
            }
            Msg::New(folder) if !self.in_trash() => {
                if self.desktop.is_some() && !files::is_directory(self.path()) {
                    fs::create_dir_all(self.path())?;
                    self.arm_watch();
                }
                let name = if folder {
                    "New folder"
                } else {
                    "New text file.txt"
                };
                let path = unique_destination(self.path(), name.as_ref());
                if folder {
                    fs::create_dir(&path)?;
                } else {
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                }
                self.collapsed[usize::from(!folder)] = false;
                self.reload()?;
                self.begin_rename(path)?;
            }
            Msg::Group(index) => self.collapsed[index] = !self.collapsed[index],
            Msg::Scroll(offset) => {
                self.scroll = offset;
                self.reveal = None;
            }
            Msg::Grid(grid) => {
                self.grid = grid;
                self.scroll = 0.0;
                self.reveal = None;
            }
            Msg::Sort(date) => {
                self.sort_date = date;
                self.reload()?;
            }
            Msg::ShowHidden => {
                let _ = self.config.reload();
                let mut config = self.config.current().clone();
                let next = !config.show_hidden_files();
                config.set_show_hidden_files(next);
                self.config.save(config).map_err(io::Error::other)?;
                self.show_hidden = next;
                if self.desktop.is_none() || files::is_directory(self.path()) {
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
}

impl App for Lattice {
    type Msg = Msg;

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.apply_motion(cx);
        if self.open_menu && self.desktop.is_none() {
            self.menu = Some(MenuState::new(
                self.menu_spec(Target::Background),
                self.breakpoint,
                MenuAnchor::Point(Point::new(208.0, 84.0)),
                self.now,
                self.motion,
            ));
        }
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
        let result = self.handle(msg, cx);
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
        if self.desktop.is_none() {
            self.breakpoint = Breakpoint::from_logical_width(size.width);
        }
        Redraw::View
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::new();
        sources.push(Source::new(u32::MAX, self.config_watch.as_fd()));
        if let Some(CompressDialog::Running { job, .. }) = &self.compress {
            sources.push(Source::new(COMPRESS_SOURCE, job.as_fd()));
        }
        if let Some(watch) = self.desktop.as_ref().and_then(|d| d.logo_watch.as_ref()) {
            sources.push(Source::new(LOGO_CACHE_SOURCE, watch.as_fd()));
        }
        if let Some(watch) = &self.watch {
            sources.push(Source::new(0, watch.as_fd()));
        }
        for (i, (_, fd)) in self.children.iter().enumerate() {
            sources.push(Source::new(i as u32 + 1, fd.as_fd()));
        }
        sources
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
        if id == COMPRESS_SOURCE {
            if let Some(CompressDialog::Running { job, snapshot }) = &mut self.compress {
                job.drain();
                let next = job.snapshot();
                match next.phase {
                    zip::Phase::Scanning | zip::Phase::Writing => {
                        *snapshot = next;
                        return Redraw::View;
                    }
                    zip::Phase::Done { size, skipped } => {
                        let destination = job.destination().to_path_buf();
                        self.compress = Some(CompressDialog::Finished {
                            destination: destination.clone(),
                            size,
                            skipped,
                        });
                        if self.desktop.is_none() || files::is_directory(self.path()) {
                            let _ = self.reload();
                        }
                        if destination.parent() == Some(self.path()) {
                            self.selected = Some(destination.clone());
                            self.reveal = Some(destination);
                        }
                        return Redraw::View;
                    }
                    zip::Phase::Cancelled => {
                        self.compress = None;
                        return Redraw::View;
                    }
                    zip::Phase::Error(error) => {
                        let name = view::basename(job.destination());
                        self.compress = Some(CompressDialog::Failed { name, error });
                        return Redraw::View;
                    }
                }
            }
            return Redraw::None;
        }
        if id == LOGO_CACHE_SOURCE {
            if let Some(watch) = self.desktop.as_mut().and_then(|d| d.logo_watch.as_mut())
                && watch.changed().unwrap_or(false)
            {
                self.refresh_desktop_programs(true);
                return Redraw::View;
            }
            return Redraw::None;
        }
        if id == u32::MAX {
            if self.config_watch.changed().unwrap_or(false) && self.config.reload().unwrap_or(false)
            {
                self.apply_motion(cx);
                let show_hidden = self.config.current().show_hidden_files();
                if self.show_hidden != show_hidden {
                    self.show_hidden = show_hidden;
                    if self.desktop.is_none() || files::is_directory(self.path()) {
                        let _ = self.reload();
                    }
                }
                self.refresh_desktop_programs(true);
                return Redraw::View;
            }
            return Redraw::None;
        }
        if id != 0 {
            // Several descriptors can be returned in the same poll batch.
            self.children
                .retain_mut(|(child, _)| !matches!(child.try_wait(), Ok(Some(_))));
            return Redraw::None;
        }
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
            let exists = files::is_directory(self.path());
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

    fn on_protocol(&mut self, opcode: u16, body: &[u8], cx: &mut UpdateCx) -> Redraw {
        if self.desktop.is_some() {
            if opcode == 2 {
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
        if let Some(menu) = &mut self.menu {
            let event = menu.key(key, self.now, self.motion);
            let result = self.menu_result(event, cx);
            return Some(self.report(result));
        }
        if let Some(compress) = &mut self.compress {
            match compress {
                CompressDialog::Setup { edit, error, .. } => {
                    match key.key {
                        Key::Escape => {
                            self.compress = None;
                            return Some(Redraw::View);
                        }
                        Key::Enter => return Some(self.update(Msg::CompressStart, cx)),
                        Key::Delete => {
                            edit.delete();
                            *error = None;
                        }
                        Key::Left | Key::Right | Key::Home | Key::End => {
                            edit.move_caret(
                                matches!(key.key, Key::Right | Key::End),
                                matches!(key.key, Key::Home | Key::End),
                            );
                        }
                        Key::Backspace => {
                            edit.backspace();
                            *error = None;
                        }
                        _ => {
                            if let Some(ch) = key.text {
                                if edit.text.len() - edit.selection.len() + ch.len_utf8() <= 255 {
                                    edit.insert(ch);
                                    *error = None;
                                }
                            } else {
                                return Some(Redraw::None);
                            }
                        }
                    }
                    return Some(Redraw::View);
                }
                CompressDialog::Running { job, .. } => {
                    if key.key == Key::Escape {
                        job.cancel();
                        return Some(Redraw::View);
                    }
                    return Some(Redraw::None);
                }
                CompressDialog::Finished { .. } | CompressDialog::Failed { .. } => {
                    if matches!(key.key, Key::Enter | Key::Escape) {
                        self.compress = None;
                        return Some(Redraw::View);
                    }
                    return Some(Redraw::None);
                }
            }
        }
        if self.confirm_run.is_some() {
            let msg = match key.key {
                Key::Enter => Msg::Run,
                Key::Escape => Msg::Dismiss,
                _ => return Some(Redraw::None),
            };
            return Some(self.update(msg, cx));
        }
        if let Some((_, edit)) = &mut self.rename {
            let result = match key.key {
                Key::Escape => {
                    self.rename = None;
                    Ok(())
                }
                Key::Enter => self.finish_rename(),
                Key::Delete => {
                    edit.delete();
                    Ok(())
                }
                Key::Left | Key::Right | Key::Home | Key::End => {
                    edit.move_caret(
                        matches!(key.key, Key::Right | Key::End),
                        matches!(key.key, Key::Home | Key::End),
                    );
                    Ok(())
                }
                Key::Backspace => {
                    edit.backspace();
                    Ok(())
                }
                _ => {
                    if let Some(ch) = key.text {
                        if edit.text.len() - edit.selection.len() + ch.len_utf8() <= 255 {
                            edit.insert(ch);
                        }
                    } else {
                        return Some(Redraw::None);
                    }
                    Ok(())
                }
            };
            return Some(self.report(result.map(|()| Redraw::View)));
        }
        if !modifiers.ctrl && !modifiers.alt && matches!(key.key, Key::Up | Key::Down) {
            let mut visible = self
                .entries
                .iter()
                .filter(|entry| !self.collapsed[usize::from(!entry.directory)]);
            let mut previous = None;
            let mut next = None;
            for entry in &mut visible {
                if self.selected.as_ref() == Some(&entry.path) {
                    next = if key.key == Key::Up {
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
                return Some(Redraw::View);
            }
            return Some(Redraw::None);
        }
        let selected = self.selected.clone();
        let action = Msg::Action;
        let msg = match (key.key, modifiers.ctrl, modifiers.shift, modifiers.alt) {
            (Key::Escape, ..) => Msg::Dismiss,
            (Key::Backspace, false, false, false) if self.desktop.is_none() => {
                Msg::Go(self.path().parent()?.into())
            }
            (Key::Raw(20), true, false, false) if self.desktop.is_none() => Msg::NewTab(None),
            (Key::Raw(17), true, false, false) => Msg::CloseTab(self.active),
            (Key::Raw(35), true, false, false) => Msg::ShowHidden,
            (Key::Raw(49), true, true, false) => Msg::New(true),
            (Key::Raw(46), true, true, false) => action(Action::CopyPath(
                selected.unwrap_or_else(|| self.path().into()),
            )),
            (Key::Raw(46), true, false, false) => action(Action::Cut(selected?, false)),
            (Key::Raw(45), true, false, false) => action(Action::Cut(selected?, true)),
            (Key::Raw(47), true, false, false) => action(Action::Paste),
            (Key::Enter, false, false, true) => action(Action::Properties(
                selected.unwrap_or_else(|| self.path().into()),
            )),
            (Key::Enter, false, false, false) if !self.in_trash() => Msg::Open(selected?),
            (Key::Raw(60), false, false, false) if !self.in_trash() => {
                action(Action::Rename(selected?))
            }
            (Key::Delete, false, false, false) if !self.in_trash() => {
                action(Action::Trash(selected?))
            }
            _ => return None,
        };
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
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let trash = data_home()?.join("Trash/files");
    fs::create_dir_all(&trash)?;
    let mut initial = None;
    let mut open_menu = false;
    let mut desktop = false;
    let mut run = None;
    let mut args = std::env::args_os().skip(1);
    let mut no_animations = std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some();
    while let Some(arg) = args.next() {
        if arg == "--run" {
            // Opens the program's folder and runs it, asking first if needed.
            let path = fs::canonicalize(args.next().ok_or(io::ErrorKind::InvalidInput)?)?;
            initial = path.parent().map(Path::to_path_buf);
            run = Some(path);
        } else if arg == "--open-context-menu" {
            open_menu = true;
        } else if arg == "--no-animations" {
            no_animations = true;
        } else if arg == "--desktop" {
            desktop = true;
        } else if initial.is_none() {
            initial = Some(PathBuf::from(arg));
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
        fs::canonicalize(initial.unwrap_or_else(|| home.clone()))?
    };
    let (config, _) = crystal_config::ConfigStore::open_resilient(
        crystal_config::config_path().map_err(io::Error::other)?,
    )
    .map_err(io::Error::other)?;
    let config_watch =
        crystal_config::ConfigWatcher::new(config.path()).map_err(io::Error::other)?;
    let now = Instant::now();
    let home = fs::canonicalize(&home).unwrap_or(home);
    let mut app = Lattice {
        home,
        trash,
        user_dirs,
        tabs: vec![initial],
        active: 0,
        entries: Vec::new(),
        selected: None,
        grid: true,
        sort_date: false,
        show_hidden: config.current().show_hidden_files(),
        collapsed: [false; 2],
        watch: None,
        watching_parent: false,
        pins: Vec::new(),
        clipboard: None,
        rename: None,
        reveal: None,
        scroll: 0.0,
        menu: None,
        dialog: None,
        confirm_run: None,
        compress: None,
        drawer: Drawer::default(),
        breakpoint: Breakpoint::Desktop,
        motion: MotionPolicy::default(),
        no_animations,
        now,
        status: None,
        children: Vec::new(),
        open_menu,
        desktop: desktop.then(desktop::Desktop::default),
        config,
        config_watch,
    };
    if desktop {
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
    crystal_ui::run(
        SurfaceSpec::toplevel("Lattice", "crystal.lattice", (900, 560)),
        app,
    )
}
