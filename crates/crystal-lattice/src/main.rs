//! Lattice file manager with tabbed navigation and Freedesktop Trash support.
use crystal_sys::fd::AsFd;
use crystal_ui::client::{Canvas, Event, GlassKind, GlassRegion, Popup, Rect, Theme, Window};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut initial = None;
    let mut open_context_menu = false;
    let mut open_lasso = false;
    for argument in std::env::args_os().skip(1) {
        if argument == "--open-context-menu" {
            open_context_menu = true;
        } else if argument == "--open-lasso" {
            open_lasso = true;
        } else if initial.is_none() {
            initial = Some(PathBuf::from(argument));
        } else {
            return Err("only one initial path is accepted".into());
        }
    }
    let initial = initial.unwrap_or(std::env::current_dir()?);
    let initial = fs::canonicalize(initial)?;
    let mut window = Window::connect_with_app_id("Lattice Files", "crystal.lattice", (500, 332))?;
    let mut model = Model::new(initial)?;
    let mut size = (840, 560);
    let mut configured = false;
    let mut dirty = false;
    let mut pointer = (0.0, 0.0);
    let mut modifiers = 0u32;
    let mut last_click: Option<(usize, Instant)> = None;
    let mut context_menu: Option<Popup> = None;
    let mut lasso: Option<((f64, f64), (f64, f64))> = None;
    let mut rename: Option<RenameEdit> = None;
    let mut move_clipboard = false;
    let (mut app_config, _) =
        crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(app_config.path())?;
    let mut running = true;
    while running {
        if config_watcher.changed()? {
            let _ = app_config.reload();
            dirty = true;
        }
        if let Some(text) = window.take_clipboard_text()? {
            if move_clipboard {
                model.move_paths(&text)?;
                move_clipboard = false;
            } else {
                model.paste_paths(&text)?;
            }
            dirty = true;
        }
        while let Some(event) = window.poll_event()? {
            match event {
                Event::Configure { width, height } => {
                    size = (width, height);
                    configured = true;
                    dirty = true;
                    if open_context_menu && context_menu.is_none() && !model.entries.is_empty() {
                        model.selected = Some(0);
                        model.multi_selected.clear();
                        model.multi_selected.insert(0);
                        context_menu = Some(window.create_popup(500, 180, 180, 144)?);
                    }
                    if open_lasso && lasso.is_none() {
                        let anchor = (200.0, 90.0);
                        let end = (520.0, 190.0);
                        lasso = Some((anchor, end));
                        model.select_lasso(anchor, end, size);
                    }
                }
                Event::Close => running = false,
                Event::Theme(_) => {
                    dirty = true;
                    if let Some(popup) = context_menu {
                        draw_context_menu(&mut window, popup, 180, 144)?;
                    }
                }
                Event::Key {
                    key: 1,
                    pressed: true,
                } if rename.is_none() => running = false,
                Event::PointerEnter { x, y, popup } | Event::PointerMotion { x, y, popup } => {
                    pointer = (x, y);
                    if popup.is_none()
                        && let Some((anchor, _)) = lasso
                    {
                        lasso = Some((anchor, pointer));
                        model.select_lasso(anchor, pointer, size);
                        dirty = true;
                    }
                }
                Event::PointerAxis { value, .. } => {
                    model.scroll =
                        (model.scroll as i32 + value.signum() as i32 * 3).max(0) as usize;
                    dirty = true;
                }
                Event::PointerButton {
                    button: 0x110,
                    pressed: true,
                    popup,
                } => {
                    if let Some(popup) = popup {
                        if context_menu == Some(popup) {
                            let action = (pointer.1 / 36.0) as usize;
                            match action {
                                0 => model.activate_selected()?,
                                1 => {
                                    let paths = model.selected_paths_text();
                                    if !paths.is_empty() {
                                        window.set_clipboard_text(&paths)?;
                                        model.status = "PATH COPIED".into();
                                    }
                                }
                                2 => rename = model.begin_rename(),
                                3 => model.trash_selected()?,
                                _ => {}
                            }
                            window.destroy_popup(popup)?;
                            context_menu = None;
                        }
                    } else if pointer.1 < 42.0 {
                        if pointer.0 < 48.0 {
                            model.go_parent()?;
                        } else if pointer.0 > size.0 as f64 - 54.0 {
                            model.grid = !model.grid;
                        }
                    } else if pointer.1 < 78.0 && pointer.0 > 190.0 {
                        let tab = ((pointer.0 - 190.0) / 150.0) as usize;
                        if tab < model.tabs.len() {
                            model.active = tab;
                            model.reload()?;
                        }
                    } else if pointer.0 < 190.0 && (80.0..208.0).contains(&pointer.1) {
                        let location = ((pointer.1 - 80.0) / 32.0) as usize;
                        model.open_location(location)?;
                    } else if let Some(index) = model.entry_at(pointer, size) {
                        model.selected = Some(index);
                        model.multi_selected.clear();
                        model.multi_selected.insert(index);
                        let double = last_click.is_some_and(|(previous, when)| {
                            previous == index && when.elapsed() <= Duration::from_millis(500)
                        });
                        last_click = Some((index, Instant::now()));
                        if double {
                            model.activate_selected()?;
                        }
                    } else {
                        model.selected = None;
                        model.multi_selected.clear();
                        lasso = Some((pointer, pointer));
                    }
                    dirty = true;
                }
                Event::PointerButton {
                    button: 0x110,
                    pressed: false,
                    popup: None,
                } => {
                    if let Some((anchor, end)) = lasso.take() {
                        model.select_lasso(anchor, end, size);
                        dirty = true;
                    }
                }
                Event::PointerButton {
                    button: 0x111,
                    pressed: true,
                    popup: None,
                } => {
                    if let Some(index) = model.entry_at(pointer, size) {
                        if let Some(popup) = context_menu.take() {
                            window.destroy_popup(popup)?;
                        }
                        model.selected = Some(index);
                        model.multi_selected.clear();
                        model.multi_selected.insert(index);
                        let popup = window.create_popup(
                            pointer.0.round() as i32,
                            pointer.1.round() as i32,
                            180,
                            144,
                        )?;
                        context_menu = Some(popup);
                        dirty = true;
                    }
                }
                Event::PopupConfigure {
                    popup,
                    width,
                    height,
                } if context_menu == Some(popup) => {
                    draw_context_menu(&mut window, popup, width, height)?;
                }
                Event::PopupDone { popup } if context_menu == Some(popup) => {
                    window.destroy_popup(popup)?;
                    context_menu = None;
                }
                Event::Modifiers { depressed, .. } => modifiers = depressed,
                Event::Key { key, pressed: true } => {
                    let control = modifiers & 4 != 0;
                    let shift = modifiers & 1 != 0;
                    if let Some(edit) = rename.as_mut() {
                        match key {
                            1 => rename = None,
                            14 => {
                                edit.replace_on_type = false;
                                edit.text.pop();
                            }
                            28 => {
                                let name = edit.text.clone();
                                rename = None;
                                if let Err(error) = model.rename_selected(&name) {
                                    model.status = format!("RENAME FAILED: {error}");
                                    rename = Some(RenameEdit {
                                        text: name,
                                        replace_on_type: false,
                                    });
                                }
                            }
                            _ if !control => {
                                if let Some(character) = filename_key(key, shift) {
                                    if edit.replace_on_type {
                                        edit.text.clear();
                                        edit.replace_on_type = false;
                                    }
                                    if edit.text.chars().count() < 255 {
                                        edit.text.push(character);
                                    }
                                }
                            }
                            _ => {}
                        }
                    } else if control && key == 45 {
                        let paths = model.selected_paths_text();
                        if !paths.is_empty() {
                            window.set_clipboard_text(&paths)?;
                            move_clipboard = true;
                            model.status = "CUT PATHS".into();
                        }
                    } else if control && key == 46 {
                        let paths = model.selected_paths_text();
                        if !paths.is_empty() {
                            window.set_clipboard_text(&paths)?;
                            move_clipboard = false;
                            model.status = "PATH COPIED".into();
                        }
                    } else if control && key == 47 {
                        window.request_clipboard_text()?;
                    } else {
                        match key {
                            14 => model.go_parent()?,
                            28 => model.activate_selected()?,
                            63 => model.reload()?,
                            60 => rename = model.begin_rename(),
                            111 => model.trash_selected()?,
                            20 if control => model.new_tab()?,
                            17 if control => model.close_tab()?,
                            49 if control && shift => model.create_folder()?,
                            35 if control => {
                                model.show_hidden = !model.show_hidden;
                                model.reload()?;
                            }
                            103 => model.move_selection(-1),
                            108 => model.move_selection(1),
                            _ => {}
                        }
                    }
                    dirty = true;
                }
                _ => {}
            }
        }
        if dirty && configured {
            render(&mut window, &model, size.0, size.1, lasso, rename.as_ref())?;
            dirty = false;
        }
        if running {
            window.wait(&[config_watcher.as_fd()], None)?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct Entry {
    name: String,
    path: PathBuf,
    directory: bool,
    size: u64,
}

struct RenameEdit {
    text: String,
    replace_on_type: bool,
}

struct Model {
    tabs: Vec<PathBuf>,
    active: usize,
    entries: Vec<Entry>,
    selected: Option<usize>,
    multi_selected: HashSet<usize>,
    scroll: usize,
    grid: bool,
    show_hidden: bool,
    status: String,
}

impl Model {
    fn new(path: PathBuf) -> io::Result<Self> {
        let mut model = Self {
            tabs: vec![path],
            active: 0,
            entries: Vec::new(),
            selected: None,
            multi_selected: HashSet::new(),
            scroll: 0,
            grid: false,
            show_hidden: false,
            status: String::new(),
        };
        model.reload()?;
        Ok(model)
    }

    fn path(&self) -> &Path {
        &self.tabs[self.active]
    }

    fn reload(&mut self) -> io::Result<()> {
        self.entries = read_entries(self.path(), self.show_hidden)?;
        self.selected = None;
        self.multi_selected.clear();
        self.scroll = 0;
        self.status = format!("{} ITEMS", self.entries.len());
        Ok(())
    }

    fn go_parent(&mut self) -> io::Result<()> {
        if let Some(parent) = self.path().parent().map(Path::to_path_buf) {
            self.tabs[self.active] = parent;
            self.reload()?;
        }
        Ok(())
    }

    fn open_location(&mut self, index: usize) -> io::Result<()> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is unset"))?;
        let path = match index {
            0 => home,
            1 => home.join("Desktop"),
            2 => home.join("Documents"),
            3 => home.join("Downloads"),
            _ => return Ok(()),
        };
        if !path.is_dir() {
            self.status = format!("{} UNAVAILABLE", path.display());
            return Ok(());
        }
        self.tabs[self.active] = fs::canonicalize(path)?;
        self.reload()
    }

    fn activate_selected(&mut self) -> io::Result<()> {
        let Some(entry) = self
            .selected
            .and_then(|index| self.entries.get(index))
            .cloned()
        else {
            return Ok(());
        };
        if entry.directory {
            self.tabs[self.active] = entry.path;
            self.reload()?;
        } else {
            open_file(&entry.path)?;
            self.status = format!("OPENED {}", entry.name.to_uppercase());
        }
        Ok(())
    }

    fn begin_rename(&self) -> Option<RenameEdit> {
        let entry = self.selected.and_then(|index| self.entries.get(index))?;
        Some(RenameEdit {
            text: entry.name.clone(),
            replace_on_type: true,
        })
    }

    fn rename_selected(&mut self, name: &str) -> io::Result<()> {
        let Some(entry) = self
            .selected
            .and_then(|index| self.entries.get(index))
            .cloned()
        else {
            return Ok(());
        };
        validate_filename(name)?;
        let destination = entry.path.with_file_name(name);
        if destination != entry.path && destination.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "an item with that name already exists",
            ));
        }
        fs::rename(&entry.path, &destination)?;
        self.reload()?;
        self.selected = self
            .entries
            .iter()
            .position(|item| item.path == destination);
        if let Some(selected) = self.selected {
            self.multi_selected.insert(selected);
        }
        self.status = format!("RENAMED TO {name}");
        Ok(())
    }

    fn new_tab(&mut self) -> io::Result<()> {
        self.tabs.push(self.path().to_path_buf());
        self.active = self.tabs.len() - 1;
        self.reload()
    }

    fn close_tab(&mut self) -> io::Result<()> {
        if self.tabs.len() > 1 {
            self.tabs.remove(self.active);
            self.active = self.active.min(self.tabs.len() - 1);
            self.reload()?;
        }
        Ok(())
    }

    fn move_selection(&mut self, delta: i32) {
        if self.entries.is_empty() {
            return;
        }
        let current = self.selected.unwrap_or(0) as i32;
        let selected = (current + delta).clamp(0, self.entries.len() as i32 - 1) as usize;
        self.selected = Some(selected);
        self.multi_selected.clear();
        self.multi_selected.insert(selected);
    }

    fn create_folder(&mut self) -> io::Result<()> {
        let mut suffix = 0;
        let path = loop {
            let name = if suffix == 0 {
                "New Folder".into()
            } else {
                format!("New Folder {suffix}")
            };
            let path = self.path().join(name);
            if !path.exists() {
                break path;
            }
            suffix += 1;
        };
        fs::create_dir(&path)?;
        self.reload()?;
        self.selected = self.entries.iter().position(|entry| entry.path == path);
        self.multi_selected.clear();
        if let Some(selected) = self.selected {
            self.multi_selected.insert(selected);
        }
        self.status = "FOLDER CREATED".into();
        Ok(())
    }

    fn trash_selected(&mut self) -> io::Result<()> {
        let entries = self
            .multi_selected
            .iter()
            .filter_map(|index| self.entries.get(*index))
            .cloned()
            .collect::<Vec<_>>();
        if entries.is_empty() {
            return Ok(());
        }
        for entry in &entries {
            move_to_trash(&entry.path)?;
        }
        self.reload()?;
        self.status = format!("MOVED {} ITEMS TO TRASH", entries.len());
        Ok(())
    }

    fn selected_paths_text(&self) -> String {
        let mut indices = self.multi_selected.iter().copied().collect::<Vec<_>>();
        indices.sort_unstable();
        indices
            .into_iter()
            .filter_map(|index| self.entries.get(index))
            .map(|entry| entry.path.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn select_lasso(&mut self, anchor: (f64, f64), end: (f64, f64), size: (u32, u32)) {
        let left = anchor.0.min(end.0);
        let right = anchor.0.max(end.0);
        let top = anchor.1.min(end.1);
        let bottom = anchor.1.max(end.1);
        self.multi_selected.clear();
        if self.grid {
            let columns = ((size.0.saturating_sub(220)) / 132).max(1) as usize;
            for index in self.scroll * columns..self.entries.len() {
                let visible = index - self.scroll * columns;
                let column = visible % columns;
                let row = visible / columns;
                let center = (264.0 + column as f64 * 132.0, 132.0 + row as f64 * 92.0);
                if center.1 >= size.1.saturating_sub(28) as f64 {
                    break;
                }
                if (left..=right).contains(&center.0) && (top..=bottom).contains(&center.1) {
                    self.multi_selected.insert(index);
                }
            }
        } else {
            for index in self.scroll..self.entries.len() {
                let visible = index - self.scroll;
                let center = (300.0, 109.0 + visible as f64 * 34.0);
                if center.1 >= size.1.saturating_sub(28) as f64 {
                    break;
                }
                if (left..=right).contains(&center.0) && (top..=bottom).contains(&center.1) {
                    self.multi_selected.insert(index);
                }
            }
        }
        self.selected = self.multi_selected.iter().copied().min();
        self.status = format!("{} ITEMS SELECTED", self.multi_selected.len());
    }

    fn paste_paths(&mut self, text: &str) -> io::Result<()> {
        let sources = clipboard_paths(text);
        if sources.is_empty() {
            self.status = "CLIPBOARD HAS NO FILE PATHS".into();
            return Ok(());
        }
        let directory = self.path().to_path_buf();
        for source in &sources {
            let name = source.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "cannot copy filesystem root")
            })?;
            let destination = unique_destination(&directory, name);
            copy_path(source, &destination, 0)?;
        }
        self.reload()?;
        self.status = format!("COPIED {} ITEMS", sources.len());
        Ok(())
    }

    fn move_paths(&mut self, text: &str) -> io::Result<()> {
        let sources = clipboard_paths(text);
        if sources.is_empty() {
            self.status = "CLIPBOARD HAS NO FILE PATHS".into();
            return Ok(());
        }
        let directory = self.path().to_path_buf();
        let mut moved = 0;
        for source in &sources {
            if source.parent() == Some(directory.as_path()) {
                continue;
            }
            let name = source.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "cannot move filesystem root")
            })?;
            let destination = unique_destination(&directory, name);
            move_path(source, &destination)?;
            moved += 1;
        }
        self.reload()?;
        self.status = format!("MOVED {moved} ITEMS");
        Ok(())
    }

    fn entry_at(&self, pointer: (f64, f64), size: (u32, u32)) -> Option<usize> {
        let (x, y) = (pointer.0 as i32, pointer.1 as i32);
        if x < 196 || y < 92 || x >= size.0 as i32 || y >= size.1 as i32 - 28 {
            return None;
        }
        if self.grid {
            let columns = ((size.0.saturating_sub(220)) / 132).max(1) as usize;
            let column = ((x - 212) / 132).max(0) as usize;
            let row = ((y - 96) / 92).max(0) as usize;
            let index = (row + self.scroll) * columns + column;
            (index < self.entries.len() && column < columns).then_some(index)
        } else {
            let index = self.scroll + ((y - 92) / 34).max(0) as usize;
            (index < self.entries.len()).then_some(index)
        }
    }
}

fn clipboard_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.exists())
        .collect()
}

fn validate_filename(name: &str) -> io::Result<()> {
    let mut components = Path::new(name).components();
    if name.is_empty()
        || !matches!(components.next(), Some(std::path::Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "name must be one non-empty filename",
        ));
    }
    Ok(())
}

fn open_file(path: &Path) -> io::Result<()> {
    let opener = std::env::var_os("CRYSTAL_FILE_OPENER").unwrap_or_else(|| "xdg-open".into());
    let mut child = std::process::Command::new(opener).arg(path).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn move_path(source: &Path, destination: &Path) -> io::Result<()> {
    let source_canonical = fs::canonicalize(source)?;
    let destination_parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "move has no destination"))?;
    let parent_canonical = fs::canonicalize(destination_parent)?;
    if source_canonical.is_dir() && parent_canonical.starts_with(&source_canonical) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot move a directory inside itself",
        ));
    }
    match fs::rename(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(18) => {
            if let Err(copy_error) = copy_path(source, destination, 0) {
                let _ = remove_path(destination);
                return Err(copy_error);
            }
            // Preserve the complete destination if deleting the source fails:
            // duplicate data is safer than destroying both copies.
            remove_path(source)?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn filename_key(key: u32, shift: bool) -> Option<char> {
    let letter = match key {
        16..=25 => "qwertyuiop".chars().nth((key - 16) as usize),
        30..=38 => "asdfghjkl".chars().nth((key - 30) as usize),
        44..=50 => "zxcvbnm".chars().nth((key - 44) as usize),
        _ => None,
    };
    if let Some(letter) = letter {
        return Some(if shift {
            letter.to_ascii_uppercase()
        } else {
            letter
        });
    }
    match key {
        2..=11 => {
            let normal = "1234567890".as_bytes()[(key - 2) as usize] as char;
            let shifted = "!@#$%^&*()".as_bytes()[(key - 2) as usize] as char;
            Some(if shift { shifted } else { normal })
        }
        12 => Some(if shift { '_' } else { '-' }),
        13 => Some(if shift { '+' } else { '=' }),
        39 => Some(if shift { ':' } else { ';' }),
        40 => Some(if shift { '"' } else { '\'' }),
        41 => Some(if shift { '~' } else { '`' }),
        43 => Some(if shift { '|' } else { '\\' }),
        51 => Some(if shift { '<' } else { ',' }),
        52 => Some(if shift { '>' } else { '.' }),
        53 => Some(if shift { '?' } else { '/' }),
        57 => Some(' '),
        _ => None,
    }
}

fn unique_destination(directory: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let direct = directory.join(name);
    if !direct.exists() {
        return direct;
    }
    let name = name.to_string_lossy();
    for suffix in 1u32.. {
        let candidate = directory.join(format!("{name} copy {suffix}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

fn copy_path(source: &Path, destination: &Path, depth: usize) -> io::Result<()> {
    if depth > 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory nesting exceeds 64 levels",
        ));
    }
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "symbolic-link copying is not supported",
        ));
    }
    if metadata.is_dir() {
        fs::create_dir(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_path(
                &entry.path(),
                &destination.join(entry.file_name()),
                depth + 1,
            )?;
        }
    } else if metadata.is_file() {
        fs::copy(source, destination)?;
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only regular files and directories can be copied",
        ));
    }
    Ok(())
}

fn read_entries(path: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = fs::read_dir(path)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            Some(Entry {
                name,
                path: entry.path(),
                directory: metadata.is_dir(),
                size: metadata.len(),
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| match right.directory.cmp(&left.directory) {
        Ordering::Equal => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
        ordering => ordering,
    });
    Ok(entries)
}

fn move_to_trash(path: &Path) -> io::Result<()> {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG data directory"))?;
    move_to_trash_at(path, &data_home)
}

fn move_to_trash_at(path: &Path, data_home: &Path) -> io::Result<()> {
    let trash = data_home.join("Trash");
    let files = trash.join("files");
    let info = trash.join("info");
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot trash filesystem root"))?
        .to_string_lossy();
    let mut suffix = 0u32;
    let (destination, info_path) = loop {
        let candidate = if suffix == 0 {
            name.to_string()
        } else {
            format!("{name}.{suffix}")
        };
        let destination = files.join(&candidate);
        let info_path = info.join(format!("{candidate}.trashinfo"));
        if !destination.exists() && !info_path.exists() {
            break (destination, info_path);
        }
        suffix += 1;
    };
    let absolute = fs::canonicalize(path)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let contents = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(&absolute),
        iso_utc(timestamp)
    );
    let temporary = info_path.with_extension("trashinfo.tmp");
    fs::write(&temporary, contents)?;
    fs::rename(path, &destination)?;
    if let Err(error) = fs::rename(&temporary, &info_path) {
        let _ = fs::rename(&destination, path);
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn percent_encode_path(path: &Path) -> String {
    let mut encoded = String::new();
    // On Unix-family targets the encoded bytes are exactly the raw path bytes.
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn iso_utc(timestamp: u64) -> String {
    let days = (timestamp / 86_400) as i64;
    let seconds = timestamp % 86_400;
    let adjusted = days + 719_468;
    let era = if adjusted >= 0 {
        adjusted
    } else {
        adjusted - 146_096
    } / 146_097;
    let day_of_era = adjusted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn render(
    window: &mut Window,
    model: &Model,
    width: u32,
    height: u32,
    lasso: Option<((f64, f64), (f64, f64))>,
    rename: Option<&RenameEdit>,
) -> io::Result<()> {
    let tokens = window.tokens();
    let sidebar_w = 190.min(width);
    let mut canvas = Canvas::new(width, height, tokens.window_glass);
    if width > sidebar_w {
        canvas.blend_rect(
            sidebar_w as i32,
            0,
            width - sidebar_w,
            height,
            tokens.window_page,
        );
    }
    canvas.blend_rect(0, 0, width, 42, tokens.window_glass);
    canvas.blend_rect(0, 41, width, 1, tokens.edge);
    if sidebar_w > 0 && height > 42 {
        canvas.blend_rect(
            sidebar_w as i32 - 1,
            42,
            1,
            height.saturating_sub(42),
            tokens.edge,
        );
    }
    canvas.text(18, 16, "<", tokens.accent, 1);
    canvas.text(54, 16, "LATTICE", tokens.text, 1);
    canvas.text(
        width.saturating_sub(42) as i32,
        16,
        if model.grid { "LIST" } else { "GRID" },
        tokens.accent,
        1,
    );
    canvas.text(20, 64, "PLACES", tokens.text_3, 1);
    canvas.text(28, 96, "HOME", tokens.text, 1);
    canvas.text(28, 128, "DESKTOP", tokens.text, 1);
    canvas.text(28, 160, "DOCUMENTS", tokens.text, 1);
    canvas.text(28, 192, "DOWNLOADS", tokens.text, 1);
    for (index, tab) in model.tabs.iter().enumerate() {
        let x = 198 + index as i32 * 150;
        canvas.blend_rect(
            x,
            48,
            142,
            30,
            if index == model.active {
                tokens.window_panel
            } else {
                tokens.hover
            },
        );
        let label = tab.file_name().unwrap_or(tab.as_os_str()).to_string_lossy();
        canvas.text(
            x + 10,
            59,
            &truncate(&label, 18),
            if index == model.active {
                tokens.accent
            } else {
                tokens.text_2
            },
            1,
        );
    }
    let path = if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        std::borrow::Cow::Borrowed("/Crystal Fixture")
    } else {
        model.path().to_string_lossy()
    };
    canvas.text(
        204,
        84,
        &truncate(&path, ((width.saturating_sub(220)) / 6) as usize),
        tokens.text_2,
        1,
    );
    if model.grid {
        let columns = ((width.saturating_sub(220)) / 132).max(1) as usize;
        for (visible, entry) in model
            .entries
            .iter()
            .skip(model.scroll * columns)
            .enumerate()
        {
            let column = visible % columns;
            let row = visible / columns;
            let x = 212 + column as i32 * 132;
            let y = 100 + row as i32 * 92;
            if y + 82 >= height as i32 - 28 {
                break;
            }
            let index = model.scroll * columns + visible;
            if model.multi_selected.contains(&index) {
                canvas.blend_rect(x - 6, y - 6, 120, 78, tokens.press);
            }
            canvas.fill_rect(
                x + 24,
                y,
                48,
                42,
                if entry.directory {
                    tokens.accent
                } else {
                    tokens.text_3
                },
            );
            canvas.text(x, y + 54, &truncate(&entry.name, 17), tokens.text, 1);
        }
    } else {
        for (visible, entry) in model.entries.iter().skip(model.scroll).enumerate() {
            let y = 94 + visible as i32 * 34;
            if y + 32 >= height as i32 - 28 {
                break;
            }
            let index = model.scroll + visible;
            if model.multi_selected.contains(&index) {
                canvas.blend_rect(198, y - 2, width.saturating_sub(210), 31, tokens.press);
                canvas.fill_rect(198, y - 2, 3, 31, tokens.accent);
            }
            canvas.fill_rect(
                212,
                y + 4,
                18,
                16,
                if entry.directory {
                    tokens.accent
                } else {
                    tokens.text_3
                },
            );
            canvas.text(242, y + 8, &truncate(&entry.name, 50), tokens.text, 1);
            if !entry.directory {
                canvas.text(
                    width.saturating_sub(112) as i32,
                    y + 8,
                    &format_size(entry.size),
                    tokens.text_2,
                    1,
                );
            }
        }
    }
    canvas.blend_rect(
        sidebar_w as i32,
        height.saturating_sub(28) as i32,
        width.saturating_sub(sidebar_w),
        28,
        tokens.window_glass,
    );
    canvas.text(
        204,
        height.saturating_sub(18) as i32,
        &truncate(&model.status, 60),
        tokens.text_2,
        1,
    );
    if let Some((anchor, end)) = lasso {
        let x = anchor.0.min(end.0).round() as i32;
        let y = anchor.1.min(end.1).round() as i32;
        let selection_width = (anchor.0 - end.0).abs().round() as u32;
        let selection_height = (anchor.1 - end.1).abs().round() as u32;
        canvas.fill_rect(x, y, selection_width, 2, tokens.accent);
        canvas.fill_rect(x, y, 2, selection_height, tokens.accent);
        canvas.fill_rect(
            x,
            y + selection_height.saturating_sub(2) as i32,
            selection_width,
            2,
            tokens.accent,
        );
        canvas.fill_rect(
            x + selection_width.saturating_sub(2) as i32,
            y,
            2,
            selection_height,
            tokens.accent,
        );
    }
    if let Some(rename) = rename {
        let box_width = width.min(460).saturating_sub(48);
        let x = width.saturating_sub(box_width) / 2;
        let y = height.saturating_sub(92) / 2;
        canvas.fill_rect(x as i32 - 4, y as i32 - 4, box_width + 8, 80, tokens.accent);
        canvas.fill_rect(x as i32, y as i32, box_width, 72, tokens.window);
        canvas.text(x as i32 + 16, y as i32 + 14, "RENAME", tokens.text_2, 1);
        canvas.text(
            x as i32 + 16,
            y as i32 + 42,
            &truncate(&rename.text, (box_width.saturating_sub(32) / 6) as usize),
            tokens.text,
            1,
        );
    }
    let mut regions = Vec::new();
    if sidebar_w > 0 && height > 0 {
        regions.push(GlassRegion {
            rect: Rect {
                x: 0,
                y: 0,
                width: sidebar_w,
                height,
            },
            radius: Theme::WINDOW_RADIUS,
            kind: GlassKind::Sidebar,
        });
    }
    if width > sidebar_w && height > 0 {
        regions.push(GlassRegion {
            rect: Rect {
                x: sidebar_w as i32,
                y: 0,
                width: width - sidebar_w,
                height,
            },
            radius: Theme::WINDOW_RADIUS,
            kind: GlassKind::Page,
        });
    }
    window.set_glass_regions(&regions)?;
    window.draw_argb(width, height, canvas.pixels())
}

fn draw_context_menu(window: &mut Window, popup: Popup, width: u32, height: u32) -> io::Result<()> {
    let tokens = window.tokens();
    let mut canvas = Canvas::new(width, height, tokens.glass_strong);
    canvas.fill_rect(0, 0, 3, height, tokens.accent);
    canvas.text(16, 14, "OPEN", tokens.text, 1);
    canvas.text(16, 50, "COPY PATH", tokens.text, 1);
    canvas.text(16, 86, "RENAME", tokens.text, 1);
    canvas.text(16, 122, "MOVE TO TRASH", tokens.error, 1);
    window.set_popup_glass_regions(
        popup,
        &[GlassRegion {
            rect: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            radius: Theme::MENU_RADIUS,
            kind: GlassKind::Panel,
        }],
    )?;
    window.draw_popup_argb(popup, width, height, canvas.pixels())
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() > limit && limit >= 3 {
        let mut result = value.chars().take(limit - 3).collect::<String>();
        result.push_str("...");
        result
    } else {
        value.chars().take(limit).collect()
    }
}

fn format_size(size: u64) -> String {
    if size >= 1024 * 1024 * 1024 {
        format!("{} GB", size / (1024 * 1024 * 1024))
    } else if size >= 1024 * 1024 {
        format!("{} MB", size / (1024 * 1024))
    } else if size >= 1024 {
        format!("{} KB", size / 1024)
    } else {
        format!("{size} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_directories_first_and_hides_dotfiles() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-sort-{}", std::process::id()));
        fs::create_dir_all(root.join("z-dir")).unwrap();
        fs::write(root.join("a-file"), b"a").unwrap();
        fs::write(root.join(".hidden"), b"h").unwrap();
        let entries = read_entries(&root, false).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["z-dir", "a-file"]
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn trash_move_writes_encoded_info_and_preserves_payload() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-trash-{}", std::process::id()));
        let data = root.join("data");
        let source_dir = root.join("source");
        fs::create_dir_all(&source_dir).unwrap();
        let source = source_dir.join("hello world.txt");
        fs::write(&source, b"payload").unwrap();
        move_to_trash_at(&source, &data).unwrap();
        assert_eq!(
            fs::read(data.join("Trash/files/hello world.txt")).unwrap(),
            b"payload"
        );
        let info = fs::read_to_string(data.join("Trash/info/hello world.txt.trashinfo")).unwrap();
        assert!(info.contains("hello%20world.txt"));
        assert!(info.contains("DeletionDate=20"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn formats_freedesktop_deletion_timestamp() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00");
        assert_eq!(iso_utc(1_704_067_200), "2024-01-01T00:00:00");
    }

    #[test]
    fn recursively_copies_directories_without_overwriting() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-copy-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::create_dir_all(&destination).unwrap();
        fs::write(source.join("nested/file.txt"), b"copied").unwrap();
        let first = unique_destination(&destination, source.file_name().unwrap());
        copy_path(&source, &first, 0).unwrap();
        let second = unique_destination(&destination, source.file_name().unwrap());
        copy_path(&source, &second, 0).unwrap();
        assert_eq!(fs::read(first.join("nested/file.txt")).unwrap(), b"copied");
        assert_ne!(first, second);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn lasso_selects_every_visible_row_inside_rectangle() {
        let entries = (0..5)
            .map(|index| Entry {
                name: format!("item-{index}"),
                path: PathBuf::from(format!("/item-{index}")),
                directory: false,
                size: 0,
            })
            .collect();
        let mut model = Model {
            tabs: vec![PathBuf::from("/")],
            active: 0,
            entries,
            selected: None,
            multi_selected: HashSet::new(),
            scroll: 0,
            grid: false,
            show_hidden: false,
            status: String::new(),
        };
        model.select_lasso((200.0, 90.0), (420.0, 160.0), (800, 500));
        assert_eq!(model.multi_selected, HashSet::from([0, 1]));
        assert_eq!(model.selected, Some(0));
    }

    #[test]
    fn renames_selected_entry_and_rejects_conflicts_and_paths() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-rename-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("old.txt"), b"old").unwrap();
        fs::write(root.join("taken.txt"), b"taken").unwrap();
        let mut model = Model::new(fs::canonicalize(&root).unwrap()).unwrap();
        model.selected = model
            .entries
            .iter()
            .position(|entry| entry.name == "old.txt");
        model.rename_selected("new.txt").unwrap();
        assert_eq!(fs::read(root.join("new.txt")).unwrap(), b"old");
        assert_eq!(model.status, "RENAMED TO new.txt");
        assert!(validate_filename("../escape").is_err());
        assert!(validate_filename(".").is_err());
        assert!(model.rename_selected("taken.txt").is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn moves_payloads_without_overwrite_and_blocks_recursive_moves() {
        let root =
            std::env::temp_dir().join(format!("crystal-lattice-move-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        fs::create_dir_all(source.join("inside")).unwrap();
        fs::create_dir_all(&destination).unwrap();
        fs::write(source.join("payload"), b"moved").unwrap();
        let moved = destination.join("source");
        move_path(&source, &moved).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(moved.join("payload")).unwrap(), b"moved");
        assert!(move_path(&moved, &moved.join("inside/again")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn filename_entry_maps_physical_keys_with_shift() {
        assert_eq!(filename_key(30, false), Some('a'));
        assert_eq!(filename_key(30, true), Some('A'));
        assert_eq!(filename_key(12, true), Some('_'));
        assert_eq!(filename_key(57, false), Some(' '));
        assert_eq!(filename_key(28, false), None);
    }
}
