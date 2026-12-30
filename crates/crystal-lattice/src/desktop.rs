use super::{ClipOp, Lattice, Msg, Target, files, ops, view};
use crystal_sys::{fd::RawFd, fs, watch::DirectoryWatcher};
use crystal_ui::{
    Breakpoint, Redraw, RunOptions, SurfaceId, SurfaceRoleSpec, SurfaceSpec, UpdateCx, ViewCx,
    WireArg,
    appicon::{self, AppLogo},
    dnd,
    geom::{Insets, Point, Radii},
    icon::{self, IconName as I},
    layout::{Align, Column, PanelBox, PressStyle, Stack},
    runner,
    theme::{ColorToken, Side},
    tree::Node,
    widgets::{AppLogoView, Icon, Label, MenuAnchor, MenuState, folder_icon_with_halo},
};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

const ROLE_DESKTOP: u32 = 1;
const SET_LAYOUT_MODE: u16 = 13;
/// Shell event opcode for desktop state updates (`crystal_comp::inner::SHELL_EVT_STATE`).
pub(super) const SHELL_EVT_STATE: u16 = 2;
/// Shell event opcode for wallpaper luminance grids (`crystal_comp::inner::SHELL_EVT_WALLPAPER_LUMA`).
pub(super) const SHELL_EVT_WALLPAPER_LUMA: u16 = 9;
/// Leading header words in `SHELL_EVT_STATE` before output dimensions.
const STATE_LEADING_WORDS: usize = 4;
const PHONE_APP: u32 = 1;
const MAX_PLACEMENTS: usize = 1024;
const TASKBAR_CLEARANCE: f32 = 56.0;
const DRAG_THRESHOLD: f32 = 6.0;
/// First line of the saved desktop layout.
const LAYOUT_HEADER: &str = "crystal-desktop-layout 1";
/// Left edge of the icon grid.
const GRID_LEFT: f32 = 8.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum IconSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl IconSize {
    pub(super) fn cell(self) -> f32 {
        let base = match self {
            Self::Small => 76.0,
            Self::Medium => 96.0,
            Self::Large => 120.0,
        };
        base * (1.0 + (crystal_ui::text::control_scale() - 1.0) * 0.5)
    }
}

struct Gesture {
    origin: Point,
    end: Point,
    item: Option<PathBuf>,
}

/// Desktop icon drag that transitioned into a Wayland cross-app drag.
struct IconDrag {
    origin: Point,
    item_at: Point,
    path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WallpaperLuma {
    width: u32,
    height: u32,
    cells: Vec<u8>,
}

impl WallpaperLuma {
    /// Mean sRGB luminance (`0.0..=1.0`) of the wallpaper cells covering
    /// the desktop icon rectangle `[at.x, at.x + size] × [at.y, at.y + size]`
    /// inside `output`.
    fn mean_luma(&self, at: Point, size: f32, output: (u32, u32)) -> Option<f32> {
        if self.width == 0 || self.height == 0 || output.0 == 0 || output.1 == 0 {
            return None;
        }
        let ow = output.0 as f32;
        let oh = output.1 as f32;
        let x0 = at.x.clamp(0.0, ow);
        let y0 = at.y.clamp(0.0, oh);
        let x1 = (at.x + size).clamp(x0, ow);
        let y1 = (at.y + size).clamp(y0, oh);
        let gx0 = ((x0 / ow) * self.width as f32)
            .floor()
            .clamp(0.0, (self.width - 1) as f32) as u32;
        let gy0 = ((y0 / oh) * self.height as f32)
            .floor()
            .clamp(0.0, (self.height - 1) as f32) as u32;
        let gx1 = ((x1 / ow) * self.width as f32)
            .ceil()
            .clamp((gx0 + 1) as f32, self.width as f32) as u32;
        let gy1 = ((y1 / oh) * self.height as f32)
            .ceil()
            .clamp((gy0 + 1) as f32, self.height as f32) as u32;
        let mut sum = 0u64;
        let mut count = 0u64;
        for gy in gy0..gy1 {
            let row = gy as usize * self.width as usize;
            for gx in gx0..gx1 {
                sum += u64::from(self.cells[row + gx as usize]);
                count += 1;
            }
        }
        (count > 0).then(|| (sum as f32) / (count as f32 * 255.0))
    }

    fn side_for_rect(&self, at: Point, size: f32, output: (u32, u32)) -> Option<Side> {
        let luma = self.mean_luma(at, size, output)?;
        Some(crystal_ui::theme::pick_side(luma, None))
    }
}

#[derive(Clone, Debug)]
struct ProgramInfo {
    size: u64,
    modified: SystemTime,
    is_program: bool,
    logo: Option<AppLogo>,
}

pub(super) struct Desktop {
    pub(super) size: IconSize,
    pub(super) shown: bool,
    pub(super) layout: u32,
    phone: u32,
    output: (u32, u32),
    /// Free placements (Snap to grid off), saved across restarts.
    positions: HashMap<PathBuf, Point>,
    /// The custom icon order, used while `custom` is set.
    order: Vec<PathBuf>,
    /// Whether icons follow `order` instead of Sort by.
    pub(super) custom: bool,
    /// Where `positions`, `order`, and `custom` are saved (`None` in tests).
    layout_file: Option<PathBuf>,
    selection: Vec<PathBuf>,
    gesture: Option<Gesture>,
    wayland_drag: Option<IconDrag>,
    programs: HashMap<PathBuf, ProgramInfo>,
    wallpaper_luma: Option<WallpaperLuma>,
    pub(super) logo_watch: Option<DirectoryWatcher>,
    deterministic: bool,
}

impl Desktop {
    pub(super) fn new() -> Self {
        let deterministic = crystal_config::deterministic();
        let logo_watch = (!deterministic)
            .then(appicon::pin_logo_cache_dir)
            .flatten()
            .and_then(|dir| {
                let _ = std::fs::create_dir_all(&dir);
                DirectoryWatcher::new(&dir).ok()
            });
        Self {
            size: IconSize::Medium,
            shown: true,
            layout: 0,
            phone: 0,
            output: (1, 1),
            positions: HashMap::new(),
            order: Vec::new(),
            custom: false,
            layout_file: (!deterministic).then(layout_path).flatten(),
            selection: Vec::new(),
            gesture: None,
            wayland_drag: None,
            programs: HashMap::new(),
            wallpaper_luma: None,
            logo_watch,
            deterministic,
        }
    }

    #[cfg(test)]
    pub(super) fn for_test(output: (u32, u32)) -> Self {
        Self {
            size: IconSize::Medium,
            shown: true,
            layout: 0,
            phone: 0,
            output,
            positions: HashMap::new(),
            order: Vec::new(),
            custom: false,
            layout_file: None,
            selection: Vec::new(),
            gesture: None,
            wayland_drag: None,
            programs: HashMap::new(),
            wallpaper_luma: None,
            logo_watch: None,
            deterministic: true,
        }
    }

    pub(super) fn clear_drag(&mut self) {
        self.wayland_drag = None;
        self.gesture = None;
    }

    /// Reads the saved order and placements of the icons in `dir`.
    pub(super) fn load_layout(&mut self, dir: &Path) {
        let Some(text) = self
            .layout_file
            .as_ref()
            .and_then(|file| fs::read_to_string(file).ok())
        else {
            return;
        };
        let saved = SavedLayout::parse(&text);
        self.custom = saved.custom;
        self.order = saved
            .order
            .iter()
            .take(MAX_PLACEMENTS)
            .map(|name| dir.join(name))
            .collect();
        self.positions = saved
            .positions
            .iter()
            .take(MAX_PLACEMENTS)
            .map(|(name, at)| (dir.join(name), *at))
            .collect();
    }

    /// Saves the order and placements, dropping files that are gone.
    pub(super) fn save_layout(&self) {
        let Some(file) = &self.layout_file else {
            return;
        };
        let name = |path: &PathBuf| {
            fs::symlink_metadata(path).ok()?;
            let name = path.file_name()?.to_str()?;
            (!name.contains('\n')).then(|| name.to_owned())
        };
        let mut positions: Vec<(String, Point)> = self
            .positions
            .iter()
            .filter_map(|(path, at)| Some((name(path)?, *at)))
            .collect();
        positions.sort_by(|a, b| a.0.cmp(&b.0));
        let saved = SavedLayout {
            custom: self.custom,
            order: self.order.iter().filter_map(name).collect(),
            positions,
        };
        let result = (|| {
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent)?;
            }
            let temporary = file.with_extension("tmp");
            fs::write(&temporary, saved.format())?;
            fs::rename(&temporary, file)
        })();
        if let Err(error) = result {
            eprintln!("crystal-lattice: cannot save the desktop layout: {error}");
        }
    }

    /// Turns the custom order on or off, keeping the saved order.
    pub(super) fn set_custom(&mut self, custom: bool) {
        let custom = custom && !self.order.is_empty();
        if self.custom != custom {
            self.custom = custom;
            self.save_layout();
        }
    }

    /// Whether there is a custom order to return to.
    pub(super) fn has_order(&self) -> bool {
        !self.order.is_empty()
    }

    /// Top edge and rows of the icon grid.
    fn grid(&self) -> (f32, usize) {
        let size = self.size.cell();
        let top = if self.phone == 0 { 8.0 } else { 44.0 };
        let rows = ((self.output.1 as f32 - top - 64.0) / size)
            .floor()
            .max(1.0) as usize;
        (top, rows)
    }

    /// The grid slot under `point`, counting Trash as slot 0.
    fn slot_at(&self, point: Point) -> usize {
        let size = self.size.cell();
        let (top, rows) = self.grid();
        let column = ((point.x - GRID_LEFT) / size).floor().max(0.0) as usize;
        let row = ((point.y - top) / size)
            .floor()
            .clamp(0.0, (rows - 1) as f32) as usize;
        column * rows + row
    }

    /// Whether the grid shows an icon at `slot` (Trash is slot 0) other
    /// than `moving`: an icon in the order that was not placed freely.
    fn grid_icon_at(&self, files: &[super::Entry], slot: usize, moving: &[PathBuf]) -> bool {
        let Some(index) = slot.checked_sub(1) else {
            return true;
        };
        ordered(self, files).get(index).is_some_and(|entry| {
            !moving.contains(&entry.path) && !self.positions.contains_key(&entry.path)
        })
    }

    #[cfg(test)]
    pub(super) fn placed(&self, path: &Path) -> bool {
        self.positions.contains_key(path)
    }

    /// Whether `path` sits in the grid (not placed freely).
    pub(super) fn in_grid(&self, path: &Path, snap: bool) -> bool {
        snap || !self.positions.contains_key(path)
    }

    /// Moves `paths` so the first lands at `index` among the files (Trash
    /// not counted), and switches to the custom order. Whether it changed.
    pub(super) fn move_to(
        &mut self,
        files: &[super::Entry],
        paths: &[PathBuf],
        index: usize,
    ) -> bool {
        let mut order: Vec<PathBuf> = ordered(self, files)
            .into_iter()
            .map(|entry| entry.path.clone())
            .collect();
        let moving: Vec<PathBuf> = order
            .iter()
            .filter(|path| paths.contains(path))
            .cloned()
            .collect();
        if moving.is_empty() {
            return false;
        }
        order.retain(|path| !paths.contains(path));
        let at = index.min(order.len());
        order.splice(at..at, moving);
        order.truncate(MAX_PLACEMENTS);
        if self.custom && order == self.order {
            return false;
        }
        self.order = order;
        self.custom = true;
        true
    }
}

/// `$XDG_STATE_HOME/crystal/desktop-layout` (default `~/.local/state`).
fn layout_path() -> Option<PathBuf> {
    let state = crystal_sys::dirs::state_home()?;
    Some(state.join("crystal/desktop-layout"))
}

/// The saved desktop layout: a header line, then `custom 0|1`, one
/// `order\t<name>` line per icon in order, and one `at\t<x>\t<y>\t<name>`
/// line per placed icon. Names are file names in the desktop folder.
#[derive(Debug, Default, PartialEq)]
struct SavedLayout {
    custom: bool,
    order: Vec<String>,
    positions: Vec<(String, Point)>,
}

impl SavedLayout {
    fn parse(text: &str) -> Self {
        let mut saved = Self::default();
        let mut lines = text.lines();
        if lines.next() != Some(LAYOUT_HEADER) {
            return saved;
        }
        for line in lines {
            let mut fields = line.splitn(4, '\t');
            match fields.next() {
                Some("custom 1") => saved.custom = true,
                Some("order") => {
                    if let Some(name) = line.strip_prefix("order\t")
                        && valid_name(name)
                    {
                        saved.order.push(name.to_owned());
                    }
                }
                Some("at") => {
                    let x = fields.next().and_then(|v| v.parse::<f32>().ok());
                    let y = fields.next().and_then(|v| v.parse::<f32>().ok());
                    if let (Some(x), Some(y), Some(name)) = (x, y, fields.next())
                        && x.is_finite()
                        && y.is_finite()
                        && valid_name(name)
                    {
                        saved.positions.push((name.to_owned(), Point::new(x, y)));
                    }
                }
                _ => {}
            }
        }
        saved
    }

    fn format(&self) -> String {
        let mut text = format!(
            "{LAYOUT_HEADER}\ncustom {}\n",
            if self.custom { 1 } else { 0 }
        );
        for name in &self.order {
            text.push_str(&format!("order\t{name}\n"));
        }
        for (name, at) in &self.positions {
            text.push_str(&format!("at\t{}\t{}\t{name}\n", at.x, at.y));
        }
        text
    }
}

/// A plain file name: never a path out of the desktop folder.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/')
}

/// The desktop's files in display order: the custom order when it is on
/// (files it does not list follow, as sorted), else as sorted.
fn ordered<'a>(desk: &Desktop, files: &'a [super::Entry]) -> Vec<&'a super::Entry> {
    let mut list: Vec<&super::Entry> = files.iter().collect();
    if desk.custom && !desk.order.is_empty() {
        let rank: HashMap<&PathBuf, usize> = desk
            .order
            .iter()
            .enumerate()
            .map(|(index, path)| (path, index))
            .collect();
        list.sort_by_key(|entry| rank.get(&entry.path).copied().unwrap_or(usize::MAX));
    }
    list
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Action {
    Size(IconSize),
    Show,
    Snap,
    Layout(u32),
    Settings(&'static str),
    Start(Point),
    Drag(Point),
    End(Point),
    /// Moves an icon one slot earlier (`-1`) or later (`1`) in the order.
    Step(PathBuf, i32),
    /// Uses the saved custom order instead of Sort by.
    Custom,
}

pub(super) fn run(app: Lattice) -> io::Result<()> {
    let fd: RawFd = std::env::var("CRYSTAL_DESKTOP_FD")
        .ok()
        .and_then(|fd| fd.parse().ok())
        .filter(|fd| *fd == 3)
        .ok_or(io::ErrorKind::InvalidInput)?;
    // crystal-comp passes its authenticated socket; apps launched from the
    // desktop must never inherit it (it is taken close-on-exec).
    let stream = crystal_sys::net::take_inherited_stream(fd)?;
    crystal_ui::run_with_options(
        SurfaceSpec {
            role: SurfaceRoleSpec::Shell {
                role: ROLE_DESKTOP,
                position: (0, 0),
                title: "Desktop",
            },
            initial_size: (1, 1),
            min_size: None,
            argb: true,
        },
        RunOptions {
            stream: Some(Arc::new(stream)),
            config: Some(app.config.clone()),
            ..RunOptions::default()
        },
        app,
    )
}

impl Lattice {
    pub(super) fn desktop_state(&mut self, body: &[u8], cx: &mut UpdateCx) -> io::Result<Redraw> {
        let mut reader = crystal_wayland::Reader::new(body);
        let mut word = || reader.uint().map_err(io::Error::other);
        for _ in 0..STATE_LEADING_WORDS {
            word()?;
        }
        let output = (word()?, word()?);
        let layout = word()?;
        word()?;
        let phone = word()?;
        let Some(desk) = self.desktop.as_mut() else {
            return Ok(Redraw::None);
        };
        let changed = (desk.output, desk.layout, desk.phone) != (output, layout, phone);
        if !changed {
            return Ok(Redraw::None);
        }
        if desk.output != output {
            cx.resize_surface(SurfaceId::PRIMARY, output.0, output.1);
        }
        desk.output = output;
        desk.layout = layout;
        if desk.phone != phone {
            self.menu = None;
            self.dialog = None;
        }
        desk.phone = phone;
        self.breakpoint = if phone == 0 {
            Breakpoint::Desktop
        } else {
            Breakpoint::Compact
        };
        if std::mem::take(&mut self.open_menu) {
            self.menu = Some(MenuState::new(
                self.menu_spec(Target::Background),
                self.breakpoint,
                MenuAnchor::Point(Point::new(132.0, 112.0)),
                self.now,
                self.motion,
            ));
        }
        Ok(Redraw::View)
    }

    pub(super) fn desktop_wallpaper_luma(&mut self, body: &[u8]) -> io::Result<Redraw> {
        let mut reader = crystal_wayland::Reader::new(body);
        let width = reader.uint().map_err(io::Error::other)?;
        let height = reader.uint().map_err(io::Error::other)?;
        let cells = reader.array().map_err(io::Error::other)?.to_vec();
        if width == 0
            || height == 0
            || width.checked_mul(height).map(|n| n as usize) != Some(cells.len())
        {
            return Ok(Redraw::None);
        }
        let next = WallpaperLuma {
            width,
            height,
            cells,
        };
        let Some(desk) = self.desktop.as_mut() else {
            return Ok(Redraw::None);
        };
        if desk.wallpaper_luma.as_ref() == Some(&next) {
            return Ok(Redraw::None);
        }
        desk.wallpaper_luma = Some(next);
        Ok(Redraw::View)
    }

    pub(super) fn desktop_action(&mut self, action: Action, cx: &mut UpdateCx) -> io::Result<()> {
        let Some(desk) = self.desktop.as_mut() else {
            return Ok(());
        };
        match action {
            Action::Size(size) => desk.size = size,
            Action::Show => desk.shown = !desk.shown,
            Action::Snap => {
                let _ = self.config.reload();
                let mut config = self.config.current().clone();
                config.desktop_snap_to_grid = !config.desktop_snap_to_grid;
                self.config.save(config).map_err(io::Error::other)?;
            }
            Action::Layout(layout) => {
                cx.shell_request(SET_LAYOUT_MODE, vec![WireArg::Uint(layout)])
            }
            Action::Settings(page) => {
                self.spawn_settings(page)?;
            }
            Action::Start(point) => {
                let point = cx.pointer().unwrap_or(point);
                let snap = self.config.current().desktop_snap_to_grid;
                let item = items(desk, &self.entries, &self.trash, snap)
                    .into_iter()
                    .find(|item| inside(point, item.at, item.size))
                    .and_then(|item| (!item.shortcut).then_some(item.path));
                // Finishing an edit on the same icon requires a click elsewhere.
                if item
                    .as_ref()
                    .is_some_and(|p| self.rename.as_ref().is_some_and(|r| &r.path == p))
                {
                    return Ok(());
                }
                // A press selects the icon, so a drag moves it (or, from a
                // multiple selection, all of the selection).
                if let Some(path) = &item
                    && !desk.selection.contains(path)
                {
                    desk.selection.clear();
                    self.selected = Some(path.clone());
                }
                desk.gesture = Some(Gesture {
                    origin: point,
                    end: point,
                    item,
                });
            }
            Action::Drag(point) => self.move_gesture(cx.pointer().unwrap_or(point), false, cx),
            Action::End(point) => self.move_gesture(cx.pointer().unwrap_or(point), true, cx),
            Action::Step(path, step) => {
                desk.positions.remove(&path);
                let Some(index) = ordered(desk, &self.entries)
                    .iter()
                    .position(|entry| entry.path == path)
                else {
                    return Ok(());
                };
                let Some(index) = index.checked_add_signed(step as isize) else {
                    return Ok(());
                };
                if desk.move_to(&self.entries, &[path], index) {
                    desk.save_layout();
                }
            }
            Action::Custom => desk.set_custom(true),
        }
        Ok(())
    }

    pub(super) fn desktop_drop(
        &mut self,
        point: Point,
        action: u32,
        paths: &[PathBuf],
    ) -> io::Result<()> {
        let Some(desk) = self.desktop.as_mut() else {
            return Ok(());
        };
        // A drop on Trash trashes, and on a folder moves (or copies) into
        // it, as in a window. The folder being dragged is no target.
        let snap = self.config.current().desktop_snap_to_grid;
        let into = items(desk, &self.entries, &self.trash, snap)
            .into_iter()
            .find(|item| inside(point, item.at, item.size))
            .map(|item| item.path)
            .filter(|path| {
                !paths.contains(path) && (*path == self.trash || crate::listing::is_directory(path))
            });
        if let Some(folder) = into {
            desk.wayland_drag = None;
            return self.window_drop(super::DropTarget::Folder(folder), action, paths);
        }
        let Some(desk) = self.desktop.as_mut() else {
            return Ok(());
        };
        let cell_size = desk.size.cell();
        let output = desk.output;
        let wayland_drag = desk.wayland_drag.take();
        let snap_grid = self.config.current().desktop_snap_to_grid;
        let desktop_dir = self.path().to_path_buf();
        let is_copy = action == dnd::action::COPY;
        let mut batch = Vec::new();
        let mut layout_changed = false;
        let mut arrived = Vec::new();
        // A drop on the grid (always with Snap to grid, else on a cell that
        // shows a grid icon) moves the dragged icons to that slot and the
        // rest shift. A drop on empty space places them freely.
        let mut regrid = false;
        let mut arrive_in_grid = snap_grid;
        if let Some(desk) = self.desktop.as_mut() {
            let moved: Vec<PathBuf> = paths
                .iter()
                .filter(|src| !is_copy && src.parent() == Some(desktop_dir.as_path()))
                .cloned()
                .collect();
            let center = match &wayland_drag {
                Some(drag) if moved.contains(&drag.path) => Point::new(
                    drag.item_at.x + (point.x - drag.origin.x) + cell_size * 0.5,
                    drag.item_at.y + (point.y - drag.origin.y) + cell_size * 0.5,
                ),
                _ => point,
            };
            let slot = desk.slot_at(center);
            if !moved.is_empty() && (snap_grid || desk.grid_icon_at(&self.entries, slot, &moved)) {
                regrid = true;
                for path in &moved {
                    layout_changed |= desk.positions.remove(path).is_some();
                }
                layout_changed |= desk.move_to(&self.entries, &moved, slot.saturating_sub(1));
            }
            arrive_in_grid |= desk.grid_icon_at(&self.entries, desk.slot_at(point), &[]);
        }
        for (idx, src) in paths.iter().enumerate() {
            // A folder holding the desktop cannot go onto it.
            if desktop_dir.starts_with(src) {
                continue;
            }
            if !is_copy && src.parent() == Some(desktop_dir.as_path()) {
                if regrid {
                    continue;
                }
                let raw = if let Some(ref drag) = wayland_drag
                    && &drag.path == src
                {
                    Point::new(
                        drag.item_at.x + (point.x - drag.origin.x),
                        drag.item_at.y + (point.y - drag.origin.y),
                    )
                } else {
                    Point::new(
                        point.x - cell_size * 0.5,
                        point.y - cell_size * 0.5 + idx as f32 * cell_size,
                    )
                };
                if let Some(desk) = self.desktop.as_mut()
                    && (desk.positions.len() < MAX_PLACEMENTS || desk.positions.contains_key(src))
                {
                    desk.positions
                        .insert(src.clone(), place_at(raw, cell_size, output, snap_grid));
                    layout_changed = true;
                }
                continue;
            }
            if !crate::listing::is_directory(&desktop_dir) {
                fs::create_dir_all(&desktop_dir)?;
                self.arm_watch();
            }
            let Some(name) = src.file_name() else {
                continue;
            };
            // The name is picked here, so the icon can be placed now; the
            // worker refuses it if something took it meanwhile.
            let dest = files::unique_destination(&desktop_dir, name);
            if batch.iter().any(|op| match op {
                ops::Op::Copy(_, ops::Dest::At(at)) | ops::Op::Move(_, ops::Dest::At(at)) => {
                    *at == dest
                }
                _ => false,
            }) {
                // Two dropped items of one name: the second gets its own.
                let into = ops::Dest::Into(desktop_dir.clone());
                batch.push(if is_copy {
                    ops::Op::Copy(src.clone(), into)
                } else {
                    ops::Op::Move(src.clone(), into)
                });
                continue;
            }
            let at = ops::Dest::At(dest.clone());
            batch.push(if is_copy {
                ops::Op::Copy(src.clone(), at)
            } else {
                ops::Op::Move(src.clone(), at)
            });
            let raw = Point::new(
                point.x - cell_size * 0.5,
                point.y - cell_size * 0.5 + idx as f32 * cell_size,
            );
            if arrive_in_grid {
                arrived.push(dest);
            } else if let Some(desk) = self.desktop.as_mut()
                && desk.positions.len() < MAX_PLACEMENTS
            {
                desk.positions
                    .insert(dest, place_at(raw, cell_size, output, snap_grid));
                layout_changed = true;
            }
        }
        if layout_changed && let Some(desk) = &self.desktop {
            desk.save_layout();
        }
        // New icons land in the ordered grid where they were dropped, once
        // the worker has made them.
        let arrivals = self
            .desktop
            .as_ref()
            .filter(|_| !arrived.is_empty())
            .map(|desk| (arrived, desk.slot_at(point).saturating_sub(1)));
        self.start_ops(batch, arrivals)
    }

    fn move_gesture(&mut self, point: Point, done: bool, cx: &mut UpdateCx) {
        let Some(desk) = self.desktop.as_mut() else {
            return;
        };
        let snap = self.config.current().desktop_snap_to_grid;
        let items = items(desk, &self.entries, &self.trash, snap);
        let Some(gesture) = desk.gesture.as_mut() else {
            return;
        };
        gesture.end = point;
        let origin = gesture.origin;
        let dx = point.x - origin.x;
        let dy = point.y - origin.y;
        let moved = dx.abs() + dy.abs() > DRAG_THRESHOLD;
        if !done
            && moved
            && desk.wayland_drag.is_none()
            && let Some(path) = gesture.item.clone()
        {
            let item_at = items
                .iter()
                .find(|it| it.path == path)
                .map_or(origin, |it| it.at);
            let paths = if desk.selection.contains(&path) && desk.selection.len() > 1 {
                desk.selection.clone()
            } else {
                vec![path.clone()]
            };
            let label = if paths.len() == 1 {
                view::basename(&path)
            } else {
                format!("{} items", paths.len())
            };
            desk.wayland_drag = Some(IconDrag {
                origin,
                item_at,
                path,
            });
            desk.gesture = None;
            cx.start_file_drag(paths, dnd::action::COPY | dnd::action::MOVE, Some(label));
            return;
        }
        if gesture.item.is_none() && (moved || done) {
            desk.selection = items
                .iter()
                .filter_map(|item| {
                    let x = item.at.x + item.size * 0.5;
                    let y = item.at.y + item.size * 0.5;
                    (!item.shortcut
                        && (origin.x.min(point.x)..=origin.x.max(point.x)).contains(&x)
                        && (origin.y.min(point.y)..=origin.y.max(point.y)).contains(&y))
                    .then(|| item.path.clone())
                })
                .collect();
            self.selected = desk.selection.first().cloned();
        }
        if done {
            if moved
                && let Some(path) = gesture.item.clone()
                && let Some(found) = items.iter().find(|item| item.path == path)
            {
                let at = Point::new(found.at.x + dx, found.at.y + dy);
                let center = Point::new(at.x + found.size * 0.5, at.y + found.size * 0.5);
                let slot = desk.slot_at(center);
                let moving = [path.clone()];
                let changed = if snap || desk.grid_icon_at(&self.entries, slot, &moving) {
                    let freed = desk.positions.remove(&path).is_some();
                    desk.move_to(&self.entries, &moving, slot.saturating_sub(1)) || freed
                } else if desk.positions.len() < MAX_PLACEMENTS
                    || desk.positions.contains_key(&path)
                {
                    let placed = place_at(at, found.size, desk.output, false);
                    desk.positions.insert(path, placed);
                    true
                } else {
                    false
                };
                if changed {
                    desk.save_layout();
                }
            }
            desk.gesture = None;
        }
    }

    pub(super) fn refresh_desktop_programs(&mut self, force: bool) {
        let Some(desk) = self.desktop.as_mut() else {
            return;
        };
        if force {
            desk.programs.clear();
        }
        let config = self.config.current();
        let deterministic = desk.deterministic;
        let mut next = HashMap::with_capacity(self.entries.len());
        for entry in &self.entries {
            if entry.directory {
                continue;
            }
            if let Some(cached) = desk.programs.get(&entry.path)
                && cached.size == entry.size
                && cached.modified == entry.modified
            {
                next.insert(entry.path.clone(), cached.clone());
                continue;
            }
            let info = match runner::find(config, &entry.path) {
                Some(found) => ProgramInfo {
                    size: entry.size,
                    modified: entry.modified,
                    is_program: true,
                    logo: (!deterministic)
                        .then(|| appicon::for_program(found, &entry.path))
                        .flatten(),
                },
                None => ProgramInfo {
                    size: entry.size,
                    modified: entry.modified,
                    is_program: false,
                    logo: None,
                },
            };
            next.insert(entry.path.clone(), info);
        }
        desk.programs = next;
    }

    pub(super) fn desktop_view(&self, cx: &ViewCx<'_, Msg>) -> Node<Msg> {
        let Some(desk) = self.desktop.as_ref() else {
            return Node::column(vec![]);
        };
        if desk.phone == PHONE_APP {
            return Node::column(vec![]);
        }
        let compact = cx.is_compact();
        let bg_menu = |p| Msg::Context(Target::Background, p);
        let mut background = Node::column(vec![])
            .fill_width()
            .fill_height()
            .on_pointer_down(start)
            .on_pointer_drag(drag)
            .on_pointer_up(end)
            .on_secondary_at(bg_menu);
        if compact {
            background = background.on_long_press_at(bg_menu);
        }
        let mut layers = vec![background];
        if desk.shown {
            let snap = self.config.current().desktop_snap_to_grid;
            for item in items(desk, &self.entries, &self.trash, snap) {
                let path = item.path;
                let name = item.name;
                let glyph = item.glyph;
                let logo = item.logo;
                let shortcut = item.shortcut;
                let at = item.at;
                let size = item.size;
                let menu = Msg::Context(
                    if shortcut {
                        Target::Shortcut(path.clone())
                    } else {
                        Target::Item(path.clone())
                    },
                    at,
                );
                let cut = self
                    .clipboard
                    .as_ref()
                    .is_some_and(|clip| clip.op == ClipOp::Cut && clip.path == path);
                let opacity = if cut { 0.5 } else { 1.0 };
                let label = self.rename.as_ref().filter(|r| r.path == path).map_or_else(
                    || {
                        let large = crystal_ui::text::view_text_scale()
                            > crystal_ui::widgets::LARGE_TEXT_SCALE;
                        let mut label = Label::new(name).with_halo(true).ellipsis(true).dimmed(cut);
                        if large {
                            label = label
                                .with_style(
                                    crystal_ui::text::TextStyle::body()
                                        .with_align(crystal_ui::text::TextAlign::Center)
                                        .with_ellipsis(true),
                                )
                                .wrap(Some(2));
                        }
                        Node::label(label)
                    },
                    |r| r.edit.view().on_click(Msg::Inside),
                );
                let icon_size = (size * 0.42).round();
                // `Icon` and `folder_icon_with_halo` multiply by `control_scale()`,
                // whereas `size` already includes desktop cell scaling.
                let unscaled_icon = icon_size / crystal_ui::text::control_scale();
                let visual = if let Some(logo) = logo {
                    Node::app_logo(AppLogoView::new(logo, icon_size).with_opacity(opacity))
                } else if glyph == I::Folder {
                    folder_icon_with_halo(
                        self.emblem(&path),
                        unscaled_icon,
                        ColorToken::Text,
                        ColorToken::Window,
                        opacity,
                        true,
                    )
                } else {
                    Node::icon(
                        Icon::new(glyph)
                            .with_size(unscaled_icon)
                            .with_opacity(opacity)
                            .with_halo(true),
                    )
                };
                let mut node = Node::panel_box(
                    PanelBox::new(
                        Column::new(vec![visual, label])
                            .with_align(Align::Center)
                            .with_gap(4.0)
                            .node(),
                    )
                    .with_padding(Insets::all(6.0))
                    .with_radii(Radii::uniform(12.0))
                    .pressable(PressStyle::Selection)
                    .selected(
                        self.selected.as_ref() == Some(&path) || desk.selection.contains(&path),
                    ),
                )
                .key(format!("desktop-{}", path.display()))
                .width_px(size)
                .height_px(size)
                .stack_position(at)
                .on_secondary(menu.clone());
                if let Some(side) = desk
                    .wallpaper_luma
                    .as_ref()
                    .and_then(|grid| grid.side_for_rect(at, size, desk.output))
                {
                    node = node.with_theme_side(side);
                }
                let node = if compact {
                    node.on_click(Msg::Open(path)).on_long_press(menu)
                } else {
                    let node = node.on_double_click(Msg::Open(path.clone()));
                    if shortcut {
                        node.on_click(Msg::Inside)
                    } else {
                        node.on_click(Msg::Select(Some(path)))
                            .on_pointer_down(start)
                            .on_pointer_drag(drag)
                            .on_pointer_up(end)
                    }
                };
                layers.push(node);
            }
        }
        if let Some(Gesture {
            origin: a,
            end: b,
            item: None,
        }) = &desk.gesture
        {
            let w = (a.x - b.x).abs();
            let h = (a.y - b.y).abs();
            if w > 2.0 && h > 2.0 {
                layers.push(
                    Node::panel_box(
                        PanelBox::new(Node::column(vec![])).with_border(ColorToken::Accent),
                    )
                    .width_px(w)
                    .height_px(h)
                    .stack_position(Point::new(a.x.min(b.x), a.y.min(b.y))),
                );
            }
        }
        if let Some(menu) = &self.menu {
            layers.push(menu.view(cx.viewport(), Msg::Menu));
        }
        if let Some(dialog) = &self.dialog {
            layers.push(dialog.view_with_toggles(
                cx.viewport(),
                cx.breakpoint(),
                Msg::Dismiss,
                Msg::Inside,
                vec![("Show hidden files", self.show_hidden, Msg::ShowHidden)],
            ));
        }
        layers.extend(self.run_prompt(cx));
        layers.extend(self.compress_prompt(cx));
        Node::stack(Stack::new(layers).with_align(Align::Start, Align::Start))
            .fill_width()
            .fill_height()
    }

    /// Where `path` sits among the desktop's files, and how many there are.
    pub(super) fn desktop_slot(&self, path: &Path) -> Option<(usize, usize)> {
        let desk = self.desktop.as_ref()?;
        let files = ordered(desk, &self.entries);
        let index = files.iter().position(|entry| entry.path == path)?;
        Some((index, files.len()))
    }

    pub(super) fn desktop_program_logo(&self, path: &std::path::Path) -> Option<AppLogo> {
        self.desktop
            .as_ref()?
            .programs
            .get(path)
            .and_then(|info| info.logo.clone())
    }
}

fn place_at(raw: Point, cell_size: f32, output: (u32, u32), snap_grid: bool) -> Point {
    let snap = |v: f32| {
        if snap_grid {
            (v / cell_size).round() * cell_size
        } else {
            v
        }
    };
    Point::new(
        snap(raw.x).clamp(0.0, (output.0 as f32 - cell_size).max(0.0)),
        snap(raw.y).clamp(
            0.0,
            (output.1 as f32 - cell_size - TASKBAR_CLEARANCE).max(0.0),
        ),
    )
}

pub(super) struct DesktopItem {
    path: PathBuf,
    name: String,
    glyph: I,
    logo: Option<AppLogo>,
    shortcut: bool,
    at: Point,
    size: f32,
}

/// For programs on the desktop, hides everything from the final `.` onward
/// (unless the only `.` is a leading dot on a hidden file).
fn display_name(name: &str, is_program: bool) -> String {
    if is_program
        && let Some((stem, _)) = name.rsplit_once('.')
        && !stem.is_empty()
    {
        return stem.to_owned();
    }
    name.to_owned()
}

/// The icons, Trash first. With `snap` they fill the grid in order;
/// without it, placed icons stay where they were dropped.
fn items(
    desk: &Desktop,
    files: &[super::Entry],
    trash: &std::path::Path,
    snap: bool,
) -> Vec<DesktopItem> {
    let size = desk.size.cell();
    let (top, rows) = desk.grid();
    let cols = ((desk.output.0 as f32 - 16.0) / size).floor().max(1.0) as usize;
    std::iter::once((trash.to_path_buf(), "Trash".into(), I::TrashCan, None, true))
        .chain(ordered(desk, files).into_iter().take(rows * cols).map(|e| {
            let program = (!e.directory).then(|| desk.programs.get(&e.path)).flatten();
            let is_program = program.is_some_and(|info| info.is_program);
            let name = display_name(&e.name, is_program);
            let logo = program.and_then(|info| info.logo.clone());
            let glyph = if is_program {
                icon::app_glyph(&name).0
            } else {
                view::glyph(&e.path, e.directory)
            };
            (e.path.clone(), name, glyph, logo, false)
        }))
        .take(rows * cols)
        .enumerate()
        .map(|(i, (path, name, glyph, logo, shortcut))| {
            let flow = || {
                Point::new(
                    GRID_LEFT + (i / rows) as f32 * size,
                    top + (i % rows) as f32 * size,
                )
            };
            let point = if snap {
                flow()
            } else {
                desk.positions.get(&path).copied().unwrap_or_else(flow)
            };
            DesktopItem {
                path,
                name,
                glyph,
                logo,
                shortcut,
                at: point,
                size,
            }
        })
        .collect()
}

fn inside(at: Point, origin: Point, size: f32) -> bool {
    (origin.x..origin.x + size).contains(&at.x) && (origin.y..origin.y + size).contains(&at.y)
}

fn start(p: Point) -> Msg {
    Msg::Desktop(Action::Start(p))
}
fn drag(p: Point) -> Msg {
    Msg::Desktop(Action::Drag(p))
}
fn end(p: Point) -> Msg {
    Msg::Desktop(Action::End(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn desktop_shows_only_trash_and_desktop_directory_entries() {
        let desk = Desktop::for_test((1280, 720));
        let trash = PathBuf::from("/home/user/.local/share/Trash/files");
        let empty = items(&desk, &[], &trash, false);
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].path, trash);
        assert_eq!(empty[0].name, "Trash");
        assert!(empty[0].shortcut);

        let entries = vec![
            super::super::Entry {
                name: "Screenshots".into(),
                path: PathBuf::from("/home/user/Desktop/Screenshots"),
                directory: true,
                size: 0,
                modified: UNIX_EPOCH,
            },
            super::super::Entry {
                name: "todo.txt".into(),
                path: PathBuf::from("/home/user/Desktop/todo.txt"),
                directory: false,
                size: 12,
                modified: UNIX_EPOCH,
            },
        ];
        let listed = items(&desk, &entries, &trash, false);
        let names: Vec<_> = listed.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["Trash", "Screenshots", "todo.txt"]);
        assert!(listed[0].shortcut);
        assert!(!listed[1].shortcut);
        assert!(!listed[2].shortcut);
    }

    #[test]
    fn desktop_hides_program_extension_and_attaches_logo() {
        let mut desk = Desktop::for_test((1280, 720));
        let trash = PathBuf::from("/home/user/.local/share/Trash/files");
        let app_path = PathBuf::from("/home/user/Desktop/Obsidian.v1.AppImage");
        let note_path = PathBuf::from("/home/user/Desktop/notes.txt");
        let logo = AppLogo {
            width: 2,
            height: 2,
            pixels: vec![0xff10_2030; 4].into(),
        };
        desk.programs.insert(
            app_path.clone(),
            ProgramInfo {
                size: 100,
                modified: UNIX_EPOCH,
                is_program: true,
                logo: Some(logo.clone()),
            },
        );
        desk.programs.insert(
            note_path.clone(),
            ProgramInfo {
                size: 20,
                modified: UNIX_EPOCH,
                is_program: false,
                logo: None,
            },
        );
        let entries = vec![
            super::super::Entry {
                name: "Obsidian.v1.AppImage".into(),
                path: app_path,
                directory: false,
                size: 100,
                modified: UNIX_EPOCH,
            },
            super::super::Entry {
                name: "notes.txt".into(),
                path: note_path,
                directory: false,
                size: 20,
                modified: UNIX_EPOCH,
            },
        ];
        let listed = items(&desk, &entries, &trash, false);
        assert_eq!(listed[1].name, "Obsidian.v1");
        assert_eq!(listed[1].logo, Some(logo));
        assert_eq!(listed[2].name, "notes.txt");
        assert_eq!(listed[2].logo, None);

        assert_eq!(display_name("Spotify.desktop", true), "Spotify");
        assert_eq!(display_name("Setup.EXE", true), "Setup");
        assert_eq!(display_name("tool", true), "tool");
        assert_eq!(display_name(".hidden", true), ".hidden");
        assert_eq!(display_name(".hidden.sh", true), ".hidden");
        assert_eq!(display_name("notes.txt", false), "notes.txt");
    }

    #[test]
    fn desktop_icon_samples_its_own_pixel_area_on_split_wallpaper() {
        // 4×2 grid: left half dark (20/255), right half bright (235/255).
        let grid = WallpaperLuma {
            width: 4,
            height: 2,
            cells: vec![20, 20, 235, 235, 20, 20, 235, 235],
        };
        let output = (1280, 720);
        assert_eq!(
            grid.side_for_rect(Point::new(8.0, 8.0), 96.0, output),
            Some(Side::Dim)
        );
        assert_eq!(
            grid.side_for_rect(Point::new(960.0, 8.0), 96.0, output),
            Some(Side::Bright)
        );
    }

    fn entry(dir: &Path, name: &str) -> super::super::Entry {
        super::super::Entry {
            name: name.into(),
            path: dir.join(name),
            directory: false,
            size: 1,
            modified: UNIX_EPOCH,
        }
    }

    #[test]
    fn snapped_icons_reorder_and_free_ones_keep_their_place() {
        let dir =
            std::env::temp_dir().join(format!("lattice-desktop-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let files: Vec<_> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|name| {
                fs::write(dir.join(name), "").unwrap();
                entry(&dir, name)
            })
            .collect();
        let trash = PathBuf::from("/trash");
        let mut desk = Desktop::for_test((1280, 720));
        desk.layout_file = Some(dir.join("state/desktop-layout"));
        let names = |desk: &Desktop, snap: bool| -> Vec<String> {
            items(desk, &files, &trash, snap)
                .into_iter()
                .skip(1)
                .map(|item| item.name)
                .collect()
        };
        assert_eq!(names(&desk, true), ["a", "b", "c", "d"]);

        // Dropping "a" on the third file's cell puts it there; the rest shift.
        let size = desk.size.cell();
        let third = items(&desk, &files, &trash, true)[3].at;
        let slot = desk.slot_at(Point::new(third.x + size * 0.5, third.y + size * 0.5));
        assert_eq!(slot, 3);
        assert!(desk.move_to(&files, &[dir.join("a")], slot - 1));
        assert!(desk.custom);
        assert_eq!(names(&desk, true), ["b", "c", "a", "d"]);
        // Snapped icons ignore free placements.
        desk.positions
            .insert(dir.join("d"), Point::new(600.0, 300.0));
        assert_eq!(items(&desk, &files, &trash, true)[4].at.x, GRID_LEFT);
        assert_eq!(
            items(&desk, &files, &trash, false)[4].at,
            Point::new(600.0, 300.0)
        );
        // Moving to where it already is changes nothing.
        assert!(!desk.move_to(&files, &[dir.join("a")], 2));
        // Files the order does not list follow it, as sorted.
        let mut more = files.clone();
        more.insert(0, entry(&dir, "0-new"));
        assert_eq!(
            ordered(&desk, &more)
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["b", "c", "a", "d", "0-new"]
        );

        // Both survive a restart.
        desk.save_layout();
        let mut restarted = Desktop::for_test((1280, 720));
        restarted.layout_file = desk.layout_file.clone();
        restarted.load_layout(&dir);
        assert!(restarted.custom);
        assert_eq!(restarted.order, desk.order);
        assert_eq!(restarted.positions, desk.positions);
        // Sort by turns the custom order off but keeps it.
        restarted.set_custom(false);
        assert_eq!(names(&restarted, true), ["a", "b", "c", "d"]);
        restarted.set_custom(true);
        assert_eq!(names(&restarted, true), ["b", "c", "a", "d"]);
        let _ = fs::remove_dir_all(&dir);

        for size in [IconSize::Small, IconSize::Medium, IconSize::Large] {
            let cell = size.cell();
            let snapped = place_at(Point::new(cell * 1.4, cell * 2.6), cell, (1280, 720), true);
            assert_eq!(snapped, Point::new(cell, cell * 3.0));
        }
    }

    #[test]
    fn saved_layout_rejects_paths_and_bad_numbers() {
        let text = format!(
            "{LAYOUT_HEADER}\ncustom 1\norder\tnotes\ttab.txt\norder\t../escape\n\
             order\t..\nat\t10\t20\tphoto.png\nat\tNaN\t1\tbad\nat\t1\t2\tsub/dir\n"
        );
        let saved = SavedLayout::parse(&text);
        assert!(saved.custom);
        assert_eq!(saved.order, ["notes\ttab.txt"]);
        assert_eq!(
            saved.positions,
            [("photo.png".to_owned(), Point::new(10.0, 20.0))]
        );
        assert_eq!(SavedLayout::parse(&saved.format()), saved);
        assert_eq!(
            SavedLayout::parse("other\ncustom 1\n"),
            SavedLayout::default()
        );
    }
}
