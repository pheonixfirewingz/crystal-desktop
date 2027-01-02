use super::{
    ClipOp, CompressDialog, ConfirmDelete, DropTarget, Entry, Lattice, Layout, Msg, NewItem,
    PendingRun, ServerPrompt, Target, VolumeMsg, archive, files,
};
use crystal_image::PictureFormat;
use crystal_sys::fs;
pub(crate) use crystal_ui::format::basename;
use crystal_ui::format::format_bytes;
use crystal_ui::{
    ViewCx,
    geom::{Insets, Point, Radii},
    icon::IconName as I,
    layout::{Align, Column, Justify, PanelBox, PressStyle, Row, Scroll, Stack},
    text::TextStyle,
    theme::{ColorToken as C, WidgetGlass},
    tree::{Node, WidgetId},
    widgets::{
        Breadcrumb, Button, Dialog, GridView, Icon, IconButton, Label, ListView, Prompt, SubGroup,
        TabItem, Tabs, empty_state, folder_icon, progress_bar,
    },
};
use std::{
    io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const SIDEBAR_WIDTH: f32 = 180.0;
const SIDEBAR_DIVIDER: f32 = 1.0;
const PAGE_PAD_TOP: f32 = 4.0;
const PAGE_PAD_X: f32 = 12.0;
const TOOLBAR_HEIGHT: f32 = 44.0;
const PAGE_GAP: f32 = 8.0;
const PANEL_PAD: f32 = 8.0;
const GRID_PADDING_H: f32 = 37.0;
const GRID_COLUMN_GAP: f32 = 4.0;
const GRID_CELL_WIDTH: f32 = 104.0;
const GRID_ROW_HEIGHT: f32 = 92.0;
const LIST_ROW_HEIGHT: f32 = 36.0;
const GROUP_HEADER_HEIGHT: f32 = 30.0;
const GROUP_GAP: f32 = 2.0;
const PLACE_ROW_HEIGHT: f32 = 32.0;

/// The places sidebar's width, wider for larger text.
fn sidebar_width() -> f32 {
    crystal_ui::widgets::settings::sidebar_width(SIDEBAR_WIDTH)
}

/// How much fixed sizes grow with the text (1 to 2). Layout and hit
/// testing both use it, so they agree.
fn s() -> f32 {
    crystal_ui::text::control_scale()
}

/// A desktop places row's height: 32px, growing with the text so the
/// padding around a name stays even.
fn place_row_height() -> f32 {
    PLACE_ROW_HEIGHT * s()
}

struct FileGrid {
    columns: usize,
    row_height: f32,
    extents: [(usize, usize); 2],
}

impl FileGrid {
    fn new(entries: &[Entry], layout: Layout, page_width: f32) -> Self {
        let folders = entries.partition_point(|e| e.directory);
        let columns = match layout {
            Layout::Grid => ((page_width - GRID_PADDING_H + GRID_COLUMN_GAP)
                / (GRID_CELL_WIDTH * s()))
            .floor()
            .max(1.0) as usize,
            Layout::List => 1,
        };
        let row_height = match layout {
            Layout::Grid => GRID_ROW_HEIGHT * s(),
            Layout::List => LIST_ROW_HEIGHT * s(),
        };
        Self {
            columns,
            row_height,
            extents: [(0, folders), (folders, entries.len())],
        }
    }
}

pub(crate) fn glyph(path: &Path, directory: bool) -> I {
    if directory {
        return I::Folder;
    }
    if PictureFormat::has_extension(path, PictureFormat::OPAL_EXTENSIONS) {
        return I::Image;
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("zip" | "gz" | "tar") => I::FileZipper,
        Some("txt" | "md") => I::FileLines,
        _ => I::File,
    }
}

fn label(text: impl Into<String>) -> Node<Msg> {
    Node::label(Label::new(text).ellipsis(true))
}

fn button(name: I, title: &str, size: f32, msg: Msg) -> Node<Msg> {
    Node::icon_button(IconButton::new(name, title).with_size(size)).on_click(msg)
}

impl Lattice {
    /// The glyph an XDG user directory draws on its folder.
    pub(crate) fn emblem(&self, path: &Path) -> Option<I> {
        self.user_dirs
            .iter()
            .find(|(_, dir)| dir == path)
            .map(|(dir, _)| dir.glyph())
    }

    /// [`glyph`], with a user directory's own glyph in place of the folder
    /// where an emblem would be too small (lists, menus, Places).
    pub(crate) fn small_glyph(&self, path: &Path, directory: bool) -> I {
        directory
            .then(|| self.emblem(path))
            .flatten()
            .unwrap_or_else(|| glyph(path, directory))
    }

    pub(crate) fn place_name(&self, path: &Path) -> String {
        if path == self.home {
            "Home".into()
        } else if path == self.trash {
            "Trash".into()
        } else {
            basename(path)
        }
    }

    pub(crate) fn tab_glyph(&self, path: &Path) -> I {
        if path == self.home {
            I::House
        } else if path == self.trash {
            I::TrashCan
        } else {
            self.small_glyph(path, true)
        }
    }

    fn place_entries(&self) -> Vec<(PathBuf, I)> {
        std::iter::once((self.home.clone(), I::House))
            .chain(
                self.user_dirs
                    .iter()
                    .map(|(dir, path)| (path.clone(), dir.glyph())),
            )
            .chain(std::iter::once((self.trash.clone(), I::TrashCan)))
            .chain(self.pins.iter().cloned().map(|p| (p, I::Star)))
            .collect()
    }

    pub(crate) fn entry_at(&self, point: Point) -> Option<&Entry> {
        let compact = self.breakpoint.is_compact();
        let tab_h = Tabs::<Msg>::bar_height(self.breakpoint);
        let sidebar = if compact {
            0.0
        } else {
            sidebar_width() + SIDEBAR_DIVIDER
        };
        let page_w = (self.viewport.width - if compact { 0.0 } else { sidebar_width() }).max(1.0);
        let files_x0 = sidebar + PAGE_PAD_X + PANEL_PAD;
        let files_w = (page_w - 2.0 * PAGE_PAD_X - 2.0 * PANEL_PAD).max(1.0);
        let files_y0 = tab_h + PAGE_PAD_TOP + TOOLBAR_HEIGHT * s() + PAGE_GAP;
        if point.x < files_x0 || point.x > files_x0 + files_w || point.y < files_y0 {
            return None;
        }
        let local_x = point.x - files_x0;
        let local_y = point.y - files_y0 + self.scroll;
        let grid = FileGrid::new(&self.entries, self.layout, page_w);
        let mut cursor = PANEL_PAD;
        let mut group_count = 0usize;
        for (group, (start, end)) in grid.extents.into_iter().enumerate() {
            if start == end {
                continue;
            }
            cursor += GROUP_HEADER_HEIGHT * s() + if group_count > 0 { GROUP_GAP } else { 0.0 };
            group_count += 1;
            if self.collapsed[group] {
                continue;
            }
            cursor += GROUP_GAP;
            let row_count = (end - start).div_ceil(grid.columns);
            let group_h = row_count as f32 * grid.row_height;
            if local_y >= cursor && local_y < cursor + group_h {
                let row = ((local_y - cursor) / grid.row_height).floor() as usize;
                let col = if self.layout == Layout::Grid {
                    let cell_w = ((files_w + GRID_COLUMN_GAP) / grid.columns as f32).max(1.0);
                    (local_x / cell_w)
                        .floor()
                        .clamp(0.0, (grid.columns - 1) as f32) as usize
                } else {
                    0
                };
                let idx = start + row * grid.columns + col;
                return (idx < end).then(|| &self.entries[idx]);
            }
            cursor += group_h;
        }
        None
    }

    /// What a drop at `point` lands on, from `path`, the widgets there
    /// innermost first ([`crystal_ui::UpdateCx::drag_path`]): a tab, a
    /// place, a folder in the list, else the open folder.
    pub(crate) fn hit_drop_target(&self, point: Point, path: &[WidgetId]) -> DropTarget {
        let mut places = None;
        for &id in path {
            if let Some(i) = (0..self.tabs.len()).find(|i| WidgetId::from(tab_key(*i)) == id) {
                return DropTarget::Tab(i);
            }
            let places = places.get_or_insert_with(|| self.place_entries());
            if let Some((place, _)) = places
                .iter()
                .enumerate()
                .find(|(i, _)| WidgetId::from(place_key(*i)) == id)
                .map(|(_, place)| place)
            {
                return DropTarget::Place(place.clone());
            }
            if id == WidgetId::from(FILES_KEY) {
                // The folder being dragged is no target: it cannot go into
                // itself.
                return match self.entry_at(point) {
                    Some(entry)
                        if entry.directory
                            && self
                                .drag_origin
                                .as_ref()
                                .is_none_or(|drag| drag.path != entry.path) =>
                    {
                        DropTarget::Folder(entry.path.clone())
                    }
                    _ => DropTarget::CurrentDir,
                };
            }
        }
        DropTarget::CurrentDir
    }

    fn places(&self, compact: bool) -> Node<Msg> {
        let mut rows = vec![Node::label(
            Label::new("Places")
                .secondary()
                .with_style(TextStyle::caption()),
        )];
        // Home, the XDG user directories that exist, Trash, then pins.
        for (index, (path, glyph)) in self.place_entries().into_iter().enumerate() {
            let selected = path == self.path();
            let drop_here = self.drop_target.as_ref() == Some(&DropTarget::Place(path.clone()));
            let color = if selected { C::OnAccent } else { C::Text };
            let point = Point::new(28.0, 42.0 + index as f32 * place_row_height());
            let msg = Msg::Context(Target::Place(path.clone()), point);
            let mut panel = PanelBox::new(
                Row::new(vec![
                    Node::icon(Icon::sized(glyph, 16.0, color)),
                    Node::label(
                        Label::new(self.place_name(&path))
                            .with_color(color)
                            .ellipsis(true),
                    ),
                ])
                .with_gap(10.0)
                .with_align(Align::Center)
                .node(),
            )
            .with_padding(Insets::xy(8.0, 0.0))
            .with_radii(Radii::uniform(8.0))
            .pressable(if selected {
                PressStyle::Accent
            } else {
                PressStyle::Hover
            });
            if drop_here {
                panel = panel.with_border(C::Accent);
            }
            let mut row = Node::panel_box(panel)
                .fill_width()
                .height_px(if compact { 44.0 } else { place_row_height() })
                .on_click(Msg::Go(path.clone()))
                .on_middle(Msg::NewTab(Some(path)))
                .on_secondary(msg.clone())
                .key(place_key(index));
            if compact {
                row = row.on_long_press(msg);
            }
            rows.push(row);
        }
        rows.extend(self.volume_rows(compact));
        Node::scroll(Scroll::vertical(
            Column::new(rows)
                .with_padding(Insets::new(12.0, 8.0, 8.0, 8.0))
                .node(),
        ))
        .fill_width()
        .fill_height()
    }

    fn volume_rows(&self, compact: bool) -> Vec<Node<Msg>> {
        let Some(volumes) = &self.volumes else {
            return Vec::new();
        };
        let caption = |text: &str| {
            Node::label(
                Label::new(text)
                    .secondary()
                    .with_style(TextStyle::caption()),
            )
            .padding(Insets::new(10.0, 0.0, 0.0, 0.0))
        };
        let here = |mount: Option<&Path>| mount.is_some_and(|m| self.path().starts_with(m));
        let mut rows = Vec::new();
        if !volumes.drives.is_empty() || !volumes.phones.is_empty() {
            rows.push(caption("Devices"));
        }
        for drive in &volumes.drives {
            let name = if drive.locked {
                format!("{} (locked)", drive.label)
            } else {
                drive.label.clone()
            };
            let eject = (drive.mount.is_some() || drive.ejectable)
                .then(|| Msg::Volume(VolumeMsg::Eject(drive.clone())));
            rows.push(device_row(
                if drive.ejectable {
                    I::Usb
                } else {
                    I::HardDrive
                },
                &name,
                here(drive.mount.as_deref()),
                Msg::Volume(VolumeMsg::Open(drive.clone())),
                eject,
                compact,
            ));
        }
        for phone in &volumes.phones {
            rows.push(device_row(
                I::MobileScreen,
                &phone.name,
                here(phone.mount.as_deref()),
                Msg::Volume(VolumeMsg::OpenPhone(phone.clone())),
                phone
                    .mount
                    .clone()
                    .map(|mount| Msg::Volume(VolumeMsg::ClosePhone(mount))),
                compact,
            ));
        }
        rows.push(caption("Network"));
        for share in &volumes.shares {
            rows.push(device_row(
                I::Server,
                &share.name,
                here(Some(&share.mount)),
                Msg::Go(share.mount.clone()),
                Some(Msg::Volume(VolumeMsg::Disconnect(share.clone()))),
                compact,
            ));
        }
        rows.push(device_row(
            I::Plus,
            "Connect to server…",
            false,
            Msg::Volume(VolumeMsg::Connect),
            None,
            compact,
        ));
        rows
    }

    /// The server address or password question.
    pub(crate) fn server_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let prompt = self.server.as_ref()?;
        let (title, message, icon, confirm) = match prompt {
            ServerPrompt::Connect { error, .. } => (
                "Connect to server".to_owned(),
                error.clone().unwrap_or_else(|| {
                    "sftp://name@host/folder, smb://server/share, davs://host/path, or ftp://host"
                        .into()
                }),
                I::Server,
                "Connect",
            ),
            ServerPrompt::Password { title, error, .. } => (
                title.clone(),
                error
                    .clone()
                    .unwrap_or_else(|| "Enter the password.".into()),
                I::Lock,
                "Continue",
            ),
            ServerPrompt::Trust {
                host, fingerprints, ..
            } => (
                "Trust this server?".to_owned(),
                format!(
                    "This computer has not connected to {host} before. Trust it only if its \
                     key fingerprints match the ones its owner gives you: {}",
                    fingerprints.join(", ")
                ),
                I::Server,
                "Trust",
            ),
        };
        Some(
            Prompt {
                title,
                message: Some(message),
                icon: Some(icon),
                field: prompt.field().map(|f| f.node_with(Msg::PromptPointer)),
                confirm: Some((confirm.into(), Msg::PromptConfirm)),
                cancel: ("Cancel".into(), Msg::PromptCancel),
                inside: Msg::Inside,
            }
            .view(cx.viewport(), cx.breakpoint()),
        )
    }

    fn crumbs(&self) -> Node<Msg> {
        let mut segments = Vec::new();
        if self.in_trash() {
            segments.push(("Trash".into(), Msg::Go(self.trash.clone())));
        } else {
            for path in self.path().ancestors().take(64) {
                segments.push((self.place_name(path), Msg::Go(path.into())));
                if path == self.home {
                    break;
                }
            }
            segments.reverse();
        }
        Breadcrumb::build(segments)
    }

    fn item(&self, entry: &Entry, index: usize, compact: bool) -> Node<Msg> {
        let editing = self.rename.as_ref().filter(|r| r.path == entry.path);
        let cut = self
            .clipboard
            .as_ref()
            .is_some_and(|clip| clip.op == ClipOp::Cut && clip.path == entry.path);
        let opacity = if cut { 0.5 } else { 1.0 };
        let is_grid = self.layout == Layout::Grid;
        let thumbnail = (is_grid && !entry.directory)
            .then(|| self.thumbs.as_ref()?.get(&entry.path))
            .flatten();
        let image = if let Some(thumbnail) = thumbnail {
            thumbnail
                .node(6.0)
                .width_px(48.0 * s())
                .height_px(48.0 * s())
        } else if entry.directory && is_grid {
            folder_icon(
                self.emblem(&entry.path),
                36.0,
                C::Accent,
                C::OnAccent,
                opacity,
            )
        } else {
            Node::icon(
                Icon::new(self.small_glyph(&entry.path, entry.directory))
                    .with_size(if is_grid { 36.0 } else { 16.0 })
                    .with_color(if entry.directory { C::Accent } else { C::Text2 })
                    .with_opacity(opacity),
            )
        };
        let name = editing.map_or_else(
            || {
                Node::label(
                    Label::new(&entry.name)
                        .with_style(TextStyle::caption())
                        .ellipsis(true)
                        .dimmed(cut),
                )
            },
            |rename| rename.edit.view::<Msg>().on_click(Msg::Inside),
        );
        let content = if is_grid {
            Column::new(vec![image, name])
                .with_align(Align::Center)
                .with_gap(6.0)
                .node()
        } else {
            Row::new(vec![
                image,
                name.grow(1.0),
                label(date(entry)).width_px(if compact { 92.0 } else { 116.0 } * s()),
                label(if entry.directory {
                    "File folder"
                } else {
                    "File"
                })
                .width_px(64.0 * s()),
            ])
            .with_gap(8.0)
            .with_align(Align::Center)
            .node()
        };
        let select = if compact {
            Msg::Open(entry.path.clone())
        } else {
            Msg::Select(Some(entry.path.clone()))
        };
        let msg = Msg::Context(Target::Item(entry.path.clone()), Point::new(220.0, 94.0));
        let drop_here = entry.directory
            && self.drop_target.as_ref() == Some(&DropTarget::Folder(entry.path.clone()));
        let mut panel = PanelBox::new(content)
            .with_padding(Insets::all(6.0))
            .with_radii(Radii::uniform(12.0))
            .pressable(PressStyle::Selection)
            .selected(self.selected.as_ref() == Some(&entry.path) || drop_here);
        if drop_here {
            panel = panel.with_border(C::Accent);
        }
        let mut node = Node::panel_box(panel)
            .key(format!("file-{index}-{}", entry.name))
            .fill_width()
            .height_px(if is_grid { 88.0 } else { 34.0 } * s())
            .on_click(if editing.is_some() {
                Msg::Inside
            } else if self.in_trash() {
                Msg::Select(Some(entry.path.clone()))
            } else {
                select
            })
            .on_secondary(msg.clone());
        if !self.in_trash() && editing.is_none() {
            node = node
                .on_double_click(Msg::Open(entry.path.clone()))
                .on_pointer_down(Msg::DragDown)
                .on_pointer_drag(Msg::DragMove)
                .on_pointer_up(Msg::DragUp);
            if entry.directory {
                node = node.on_middle(Msg::NewTab(Some(entry.path.clone())));
            }
        }
        if compact {
            node = node.on_long_press(msg);
        }
        node
    }

    /// The scroll offset the files panel shows at `height`, and for each
    /// group the rows it builds (`first..last`, a row either side of what
    /// is on screen); `None` for an empty or collapsed group.
    fn shown_rows(&self, grid: &FileGrid, height: f32) -> (f32, [Option<(usize, usize)>; 2]) {
        let mut cursor = PANEL_PAD;
        let mut group_count = 0;
        let mut offset = self.scroll;
        let visible_height = height.max(0.0);
        for (group, (start, end)) in grid.extents.into_iter().enumerate() {
            if start == end {
                continue;
            }
            cursor += GROUP_HEADER_HEIGHT * s() + if group_count > 0 { GROUP_GAP } else { 0.0 };
            group_count += 1;
            if !self.collapsed[group] {
                cursor += GROUP_GAP;
                if let Some(path) = &self.reveal
                    && let Some(index) = self.entries[start..end]
                        .iter()
                        .position(|entry| &entry.path == path)
                {
                    let top = cursor + (index / grid.columns) as f32 * grid.row_height;
                    offset = offset.max(top + grid.row_height - visible_height).min(top);
                }
                cursor += (end - start).div_ceil(grid.columns) as f32 * grid.row_height;
            }
        }
        offset = offset.clamp(0.0, (cursor + PANEL_PAD - visible_height).max(0.0));
        cursor = PANEL_PAD;
        group_count = 0;
        let mut shown = [None; 2];
        for (group, (start, end)) in grid.extents.into_iter().enumerate() {
            if start == end {
                continue;
            }
            cursor += GROUP_HEADER_HEIGHT * s() + if group_count > 0 { GROUP_GAP } else { 0.0 };
            group_count += 1;
            if self.collapsed[group] {
                continue;
            }
            cursor += GROUP_GAP;
            let row_count = (end - start).div_ceil(grid.columns);
            let row_at = |y: f32| ((y - cursor) / grid.row_height).floor().max(0.0) as usize;
            let first = row_at(offset).saturating_sub(1).min(row_count);
            let last = (row_at(offset + visible_height) + 2)
                .min(row_count)
                .max(first);
            shown[group] = Some((first, last));
            cursor += row_count as f32 * grid.row_height;
        }
        (offset, shown)
    }

    /// The width and height of the page beside the places sidebar.
    fn page_size(&self) -> (f32, f32) {
        let sidebar = if self.breakpoint.is_compact() {
            0.0
        } else {
            sidebar_width()
        };
        let tab_height = Tabs::<Msg>::bar_height(self.breakpoint);
        let status = if self.status.is_some() { 24.0 } else { 0.0 };
        (
            self.viewport.width - sidebar,
            self.viewport.height - tab_height - 68.0 - status,
        )
    }

    /// Scrolls to `offset`. Returns whether other rows show than the view
    /// was built with; otherwise the built ones only move.
    pub(crate) fn scroll_to(&mut self, offset: f32) -> bool {
        let (width, height) = self.page_size();
        let grid = FileGrid::new(&self.entries, self.layout, width);
        let (_, before) = self.shown_rows(&grid, height);
        let revealed = self.reveal.take().is_some();
        self.scroll = offset;
        revealed || self.shown_rows(&grid, height).1 != before
    }

    /// The files (indices into the files that follow the folders in
    /// `entries`) the grid builds now, or `None` outside the grid view.
    pub(crate) fn shown_files(&self) -> Option<std::ops::Range<usize>> {
        if self.layout != Layout::Grid {
            return None;
        }
        let (width, height) = self.page_size();
        let grid = FileGrid::new(&self.entries, self.layout, width);
        let (_, shown) = self.shown_rows(&grid, height);
        let (start, end) = grid.extents[1];
        Some(shown[1].map_or(0..0, |(first, last)| {
            (first * grid.columns).min(end - start)..(last * grid.columns).min(end - start)
        }))
    }

    fn page(&self, compact: bool, width: f32, height: f32) -> Node<Msg> {
        let toolbar = {
            let mut items = Vec::new();
            if compact {
                items.push(button(
                    I::Bars,
                    "Show places",
                    36.0,
                    Msg::Drawer(!self.drawer.is_open()),
                ));
            }
            let mut crumbs = self.crumbs();
            crumbs.layout.max_width = Some((width - if compact { 116.0 } else { 72.0 }).max(32.0));
            items.push(crumbs);
            items.push(empty_space(0.0).grow(1.0));
            if !self.in_trash() {
                items.push(button(
                    I::Plus,
                    "New folder",
                    32.0,
                    Msg::New(NewItem::Folder),
                ));
            }
            Row::new(items)
                .with_gap(PAGE_GAP)
                .with_align(Align::Center)
                .node()
                .height_px(TOOLBAR_HEIGHT * s())
                .fill_width()
        };
        let grid = FileGrid::new(&self.entries, self.layout, width);
        let mut groups = Vec::new();
        let (offset, shown) = self.shown_rows(&grid, height);
        for (group, (start, end)) in grid.extents.into_iter().enumerate() {
            if start == end {
                continue;
            }
            let content = shown[group].map(|(first, last)| {
                let row_count = (end - start).div_ceil(grid.columns);
                let items = (start + first * grid.columns..(start + last * grid.columns).min(end))
                    .map(|i| self.item(&self.entries[i], i, compact))
                    .collect();
                let rows = match self.layout {
                    Layout::Grid => GridView::fixed(items, grid.columns),
                    Layout::List => ListView::build(items),
                };
                Node::column(vec![
                    empty_space(first as f32 * grid.row_height),
                    rows.height_px((last - first) as f32 * grid.row_height),
                    empty_space((row_count - last) as f32 * grid.row_height),
                ])
                .fill_width()
            });
            groups.push(
                SubGroup::build(
                    if group == 0 { "Folders" } else { "Files" },
                    end - start,
                    content,
                    Msg::Group(group),
                )
                .key(format!("group-{group}")),
            );
        }
        let mut files = if groups.is_empty() {
            // The same empty state as empty shell panels, centred in the view.
            let (icon, text) = if self.listing.is_some() {
                (I::Folder, "Waiting for the folder\u{2026}")
            } else if self.in_trash() {
                (I::TrashCan, "Trash is empty")
            } else {
                (I::Folder, "This folder is empty")
            };
            Column::new(vec![empty_state(icon, text)])
                .with_align(Align::Center)
                .with_justify(Justify::Center)
                .node()
                .key("files-empty")
        } else {
            let items = Node::panel_box(
                PanelBox::new(ListView::build(groups))
                    .with_background(C::WindowPanel)
                    .with_padding(Insets::all(8.0))
                    .with_border(if self.drop_target == Some(DropTarget::CurrentDir) {
                        C::Accent
                    } else {
                        C::Edge
                    })
                    .with_radii(Radii::uniform(14.0)),
            )
            .fill_width();
            Node::scroll(Scroll::vertical(items).with_offset(offset))
                .key(FILES_KEY)
                .on_scroll_position(Msg::Scroll)
        }
        .grow(1.0)
        .fill_width()
        // A click on the empty space clears the selection; it is no button.
        .semantics(
            crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Group).with_label("Files"),
        )
        .on_click(Msg::Select(None))
        .on_secondary_at(|p| Msg::Context(Target::Background, p));
        if compact {
            files = files.on_long_press_at(|p| Msg::Context(Target::Background, p));
        }
        let mut page = vec![toolbar, files];
        if let Some(status) = &self.status {
            page.push(Node::label(
                Label::new(status).with_color(C::Error).ellipsis(true),
            ));
        } else if let Some(notice) = &self.notice {
            page.push(Node::label(Label::new(notice).secondary().ellipsis(true)));
        }
        Node::panel_box(
            PanelBox::new(Column::new(page).with_gap(PAGE_GAP).node())
                .with_glass(WidgetGlass::Page)
                .with_padding(Insets::new(
                    PAGE_PAD_TOP,
                    PAGE_PAD_X,
                    PAGE_PAD_X,
                    PAGE_PAD_X,
                )),
        )
        .grow(1.0)
        .fill_height()
    }

    pub(crate) fn content(&self, cx: &ViewCx<'_, Msg>) -> Node<Msg> {
        let compact = cx.is_compact();
        let viewport = cx.viewport();
        let mut rows = Vec::new();
        let can_close = self.tabs.len() > 1;
        let drop_tab = match self.drop_target {
            Some(DropTarget::Tab(idx)) => Some(idx),
            _ => None,
        };
        let tabs = Tabs::attached(
            self.tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| {
                    let mut item =
                        TabItem::new(tab_key(i), self.place_name(&tab.path), Msg::Tab(i))
                            .with_icon(self.tab_glyph(&tab.path))
                            .on_hover(Msg::HoverTab(Some(i)), Msg::HoverTab(None));
                    if can_close {
                        item = item.on_close(Msg::CloseTab(i));
                    }
                    item
                })
                .collect(),
            self.tabs.active(),
        )
        .hovered(self.tabs.hovered())
        .drop_target(drop_tab)
        .hide_single(false)
        .on_new(Msg::NewTab(None));
        let tabs = tabs.build(cx.breakpoint()).map(|strip| {
            Node::panel_box(PanelBox::new(strip).with_glass(WidgetGlass::Panel)).fill_width()
        });
        let tab_height = if tabs.is_some() {
            Tabs::<Msg>::bar_height(cx.breakpoint())
        } else {
            0.0
        };
        rows.extend(tabs);
        let mut body = Vec::new();
        let sidebar = if compact { 0.0 } else { sidebar_width() };
        if !compact {
            body.push(
                Node::panel_box(PanelBox::new(self.places(false)).with_glass(WidgetGlass::Sidebar))
                    .width_px(sidebar)
                    .fill_height(),
            );
            body.push(
                Node::panel_box(PanelBox::new(Node::column(vec![])).with_background(C::Edge))
                    .width_px(SIDEBAR_DIVIDER)
                    .fill_height(),
            );
        }
        body.push(self.page(
            compact,
            viewport.width - sidebar,
            viewport.height - tab_height - 68.0 - if self.status.is_some() { 24.0 } else { 0.0 },
        ));
        rows.push(
            Row::new(body)
                .with_align(Align::Stretch)
                .node()
                .grow(1.0)
                .fill_width(),
        );
        let base = Node::column(rows).fill_height().fill_width();
        let mut layers = vec![base];
        if compact {
            layers.push(
                Node::column(vec![])
                    .width_px(12.0)
                    .fill_height()
                    .on_swipe(Msg::Swipe),
            );
            layers.extend(self.drawer.view(
                self.places(true),
                viewport,
                self.now,
                Msg::Drawer(false),
                Msg::Inside,
            ));
        }
        if let Some(menu) = &self.menu {
            layers.push(menu.view(viewport, Msg::Menu));
        }
        if let Some(dialog) = &self.dialog {
            layers.push(dialog.view_with_toggles(
                viewport,
                cx.breakpoint(),
                Msg::Dismiss,
                Msg::Inside,
                vec![("Show hidden files", self.show_hidden, Msg::ShowHidden)],
            ));
        }
        layers.extend(self.run_prompt(cx));
        layers.extend(self.server_prompt(cx));
        layers.extend(self.compress_prompt(cx));
        layers.extend(self.ops_prompt(cx));
        layers.extend(self.delete_prompt(cx));
        Node::stack(Stack::new(layers).with_align(Align::Start, Align::Start))
            .fill_width()
            .fill_height()
    }

    /// The first-run question for a program.
    pub(crate) fn run_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let PendingRun { path, runner, runs } = self.confirm_run.as_ref()?;
        let name = basename(path);
        let risk = "It can use your files and the network like any app you start. \
                    Run it only if you trust where it came from.";
        let message = match (runner.as_str(), runs) {
            ("Application", Some(runs)) => {
                format!("This launcher has not run before. It runs \u{201c}{runs}\u{201d}. {risk}")
            }
            ("Flatpak", Some(runs)) => format!(
                "This Flatpak reference has not run before. It runs \u{201c}{runs}\u{201d}. {risk}"
            ),
            ("AppImage", _) => format!("This app has not run before. {risk}"),
            (runner, _) => format!("This app runs with {runner}. It has not run before. {risk}"),
        };
        Some(
            Prompt {
                title: format!("Run \u{201c}{name}\u{201d}?"),
                message: Some(message),
                icon: Some(I::ShieldHalved),
                field: None,
                confirm: Some(("Run".into(), Msg::Run)),
                cancel: ("Cancel".into(), Msg::Dismiss),
                inside: Msg::Inside,
            }
            .view(cx.viewport(), cx.breakpoint()),
        )
    }

    /// "Delete forever" and "Empty Trash" ask first: neither can be undone.
    pub(crate) fn delete_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let (title, confirm) = match self.confirm_delete.as_ref()? {
            ConfirmDelete::Item(path) => (
                format!("Delete \u{201c}{}\u{201d} forever?", basename(path)),
                "Delete",
            ),
            ConfirmDelete::EmptyTrash => ("Empty Trash?".to_owned(), "Empty Trash"),
        };
        Some(
            Prompt {
                title,
                message: Some("This cannot be undone.".into()),
                icon: Some(I::TrashCan),
                field: None,
                confirm: Some((confirm.into(), Msg::ConfirmDelete)),
                cancel: ("Cancel".into(), Msg::Dismiss),
                inside: Msg::Inside,
            }
            .view(cx.viewport(), cx.breakpoint()),
        )
    }

    /// Progress of a copy, move, trash or delete, with Stop. Hide (or a
    /// click outside) leaves it running with its progress in the status
    /// line.
    pub(crate) fn ops_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let running = self.file_ops.as_ref().filter(|running| !running.hidden)?;
        let snapshot = &running.snapshot;
        let viewport = cx.viewport();
        // The prompt card's width less its padding.
        let card = (viewport.width - 16.0).max(0.0);
        let inner = if cx.is_compact() {
            card
        } else {
            card.min(360.0)
        } - 32.0;
        let fraction = snapshot.fraction();
        let percent = (fraction * 100.0).round() as u32;
        let detail = match (snapshot.current.is_empty(), snapshot.total_items) {
            (true, _) => "Counting\u{2026}".to_owned(),
            (false, 0 | 1) => snapshot.current.clone(),
            (false, total) => format!(
                "{} ({} of {total})",
                snapshot.current,
                (snapshot.done_items + 1).min(total)
            ),
        };
        let metrics = if snapshot.total_bytes > 0 {
            format!(
                "{percent}% \u{00b7} {} / {}",
                format_bytes(snapshot.done_bytes),
                format_bytes(snapshot.total_bytes)
            )
        } else {
            format!("{percent}%")
        };
        let extra = vec![
            Node::label(
                Label::new(detail)
                    .secondary()
                    .with_style(TextStyle::caption())
                    .ellipsis(true),
            ),
            progress_bar(fraction, inner),
            Node::label(
                Label::new(metrics)
                    .secondary()
                    .with_style(TextStyle::caption().with_tabular(true)),
            ),
        ];
        Some(
            Prompt {
                title: format!("{}\u{2026}", snapshot.verb),
                message: None,
                icon: None,
                field: None,
                confirm: Some(("Stop".into(), Msg::OpsStop)),
                cancel: ("Hide".into(), Msg::OpsHide),
                inside: Msg::Inside,
            }
            .view_with(viewport, cx.breakpoint(), 1.0, extra),
        )
    }

    /// Interactive ZIP compression dialog: archive name input, live progress
    /// bar with cancellation, and completion or error summary.
    pub(crate) fn compress_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let state = self.compress.as_ref()?;
        let viewport = cx.viewport();
        let width = (viewport.width - 16.0).max(0.0);
        let (width, y) = if cx.is_compact() {
            (width, 64.0_f32.min(viewport.height / 4.0))
        } else {
            (width.min(380.0), viewport.height * 0.2)
        };
        let inner_width = (width - 32.0).max(0.0);

        let (title, title_color, mut body, buttons, scrim_msg) = match state {
            CompressDialog::Setup {
                source,
                edit,
                error,
                format,
                formats,
                ..
            } => {
                let mut body = vec![
                    Node::label(
                        Label::new(format!(
                            "Archive name for \u{201c}{}\u{201d}",
                            basename(source)
                        ))
                        .secondary()
                        .with_style(TextStyle::body())
                        .ellipsis(true),
                    ),
                    Node::panel_box(
                        PanelBox::new(edit.view::<Msg>().on_click(Msg::Inside))
                            .with_background(C::Window2)
                            .with_padding(Insets::xy(10.0, 6.0))
                            .with_border(C::Accent)
                            .with_radii(Radii::uniform(8.0)),
                    )
                    .height_px(36.0)
                    .fill_width(),
                ];
                if formats.len() > 1 {
                    let chips = formats
                        .iter()
                        .map(|&option| {
                            let button =
                                Button::new(option.label()).on_click(Msg::CompressFormat(option));
                            Node::button(if option == *format {
                                button.primary()
                            } else {
                                button
                            })
                        })
                        .collect();
                    body.push(Row::new(chips).with_gap(6.0).node());
                }
                if let Some(err) = error {
                    body.push(Node::label(
                        Label::new(err.as_str())
                            .with_color(C::Error)
                            .with_style(TextStyle::caption())
                            .wrap(Some(3)),
                    ));
                }
                let buttons = vec![
                    Node::button(Button::new("Cancel").on_click(Msg::CompressCancel)),
                    Node::button(
                        Button::new("Compress")
                            .primary()
                            .on_click(Msg::CompressStart),
                    ),
                ];
                ("Compress", C::Accent, body, buttons, Msg::Dismiss)
            }
            CompressDialog::Running { job, snapshot } => {
                let dest_name = basename(job.destination());
                let fraction = snapshot.fraction();
                let percent = (fraction * 100.0).round() as u32;
                let detail = match snapshot.phase {
                    archive::Phase::Scanning => "Scanning files\u{2026}".to_owned(),
                    _ if !snapshot.current.is_empty() && snapshot.total_files > 1 => {
                        format!(
                            "Adding {} ({} of {})",
                            snapshot.current,
                            snapshot.done_files.min(snapshot.total_files),
                            snapshot.total_files
                        )
                    }
                    _ if !snapshot.current.is_empty() => format!("Adding {}", snapshot.current),
                    _ => "Writing archive\u{2026}".to_owned(),
                };
                let metrics = if snapshot.phase == archive::Phase::Scanning {
                    String::new()
                } else if snapshot.total_bytes > 0 {
                    format!(
                        "{percent}% \u{00b7} {} / {}",
                        format_bytes(snapshot.done_bytes),
                        format_bytes(snapshot.total_bytes)
                    )
                } else {
                    format!("{percent}%")
                };
                let progress_bar = progress_bar(fraction, inner_width);
                let mut body = vec![
                    Node::label(
                        Label::new(dest_name)
                            .with_style(TextStyle::body())
                            .ellipsis(true),
                    ),
                    Node::label(
                        Label::new(detail)
                            .secondary()
                            .with_style(TextStyle::caption())
                            .ellipsis(true),
                    ),
                    progress_bar,
                ];
                if !metrics.is_empty() {
                    body.push(Node::label(
                        Label::new(metrics)
                            .secondary()
                            .with_style(TextStyle::caption().with_tabular(true)),
                    ));
                }
                let buttons = vec![Node::button(
                    Button::new("Cancel").on_click(Msg::CompressCancel),
                )];
                let title = if job.extracting() {
                    "Extracting\u{2026}"
                } else {
                    "Compressing\u{2026}"
                };
                (title, C::Accent, body, buttons, Msg::Inside)
            }
            CompressDialog::Finished {
                destination,
                size,
                skipped,
                extracted,
            } => {
                let mut body = vec![Node::label(
                    Label::new(format!(
                        "{} \u{201c}{}\u{201d} ({})",
                        if *extracted {
                            "Extracted to"
                        } else {
                            "Created"
                        },
                        basename(destination),
                        format_bytes(*size)
                    ))
                    .secondary()
                    .with_style(TextStyle::body())
                    .wrap(Some(3)),
                )];
                if *skipped > 0 {
                    let noun = if *skipped == 1 { "item" } else { "items" };
                    body.push(Node::label(
                        Label::new(format!(
                            "Skipped {skipped} symbolic link or special {noun}."
                        ))
                        .secondary()
                        .with_style(TextStyle::caption())
                        .wrap(Some(2)),
                    ));
                }
                let buttons = vec![Node::button(
                    Button::new("Done").primary().on_click(Msg::Dismiss),
                )];
                let title = if *extracted {
                    "Archive extracted"
                } else {
                    "Archive created"
                };
                (title, C::Accent, body, buttons, Msg::Dismiss)
            }
            CompressDialog::Failed {
                name,
                error,
                extracting,
            } => {
                let body = vec![
                    Node::label(
                        Label::new(if *extracting {
                            format!("Could not extract into \u{201c}{name}\u{201d}")
                        } else {
                            format!("Could not create \u{201c}{name}\u{201d}")
                        })
                        .secondary()
                        .with_style(TextStyle::body())
                        .ellipsis(true),
                    ),
                    Node::label(
                        Label::new(error.as_str())
                            .with_color(C::Error)
                            .with_style(TextStyle::caption())
                            .wrap(Some(4)),
                    ),
                ];
                let buttons = vec![Node::button(Button::new("Close").on_click(Msg::Dismiss))];
                let title = if *extracting {
                    "Extraction failed"
                } else {
                    "Compression failed"
                };
                (title, C::Error, body, buttons, Msg::Dismiss)
            }
        };

        let header = Row::new(vec![
            Node::icon(Icon::sized(I::FileZipper, 20.0, title_color)),
            Node::label(
                Label::new(title)
                    .with_style(TextStyle::subhead())
                    .ellipsis(true),
            )
            .grow(1.0),
        ])
        .with_gap(10.0)
        .with_align(Align::Center)
        .node()
        .height_px(32.0)
        .fill_width();

        let mut children = Vec::with_capacity(body.len() + 2);
        children.push(header);
        children.append(&mut body);
        children.push(
            Row::new(buttons)
                .with_gap(8.0)
                .with_justify(Justify::End)
                .node()
                .fill_width(),
        );

        let card = Node::panel_box(
            PanelBox::new(Column::new(children).with_gap(12.0).node())
                .with_glass(WidgetGlass::Glass { floating: true })
                .with_radii(Radii::uniform(18.0))
                .with_padding(Insets::all(16.0)),
        )
        .width_px(width)
        .on_click(Msg::Inside);

        let scrim =
            Node::panel_box(PanelBox::new(Node::column(vec![])).with_background(C::Scrim(97)))
                .fill_width()
                .fill_height()
                .on_click(scrim_msg);

        Some(
            Node::stack(
                Stack::new(vec![
                    scrim,
                    card.stack_position(Point::new((viewport.width - width) * 0.5, y)),
                ])
                .with_align(Align::Stretch, Align::Stretch),
            )
            .fill_width()
            .fill_height(),
        )
    }
}

/// A sidebar row for a drive, phone, or share, with an eject button
/// when it can be taken away.
fn device_row(
    glyph: I,
    name: &str,
    selected: bool,
    open: Msg,
    eject: Option<Msg>,
    compact: bool,
) -> Node<Msg> {
    let color = if selected { C::OnAccent } else { C::Text };
    let mut items = vec![
        Node::icon(Icon::sized(glyph, 16.0, color)),
        Node::label(Label::new(name).with_color(color).ellipsis(true)).grow(1.0),
    ];
    if let Some(eject) = eject {
        items.push(
            Node::icon_button(IconButton::new(I::Eject, "Eject").with_size(24.0)).on_click(eject),
        );
    }
    Node::panel_box(
        PanelBox::new(
            Row::new(items)
                .with_gap(10.0)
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
    .fill_width()
    .height_px(if compact { 44.0 } else { place_row_height() })
    .on_click(open)
}

fn empty_space(height: f32) -> Node<Msg> {
    Node::column(vec![]).height_px(height)
}

fn date(entry: &Entry) -> String {
    files::iso_utc(
        entry
            .modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )[..10]
        .into()
}

fn kind(path: &Path, directory: bool) -> &'static str {
    if directory {
        return "File folder";
    }
    match glyph(path, false) {
        I::Image => "Image",
        I::FileZipper => "Archive",
        I::FileLines => "Text file",
        _ => "File",
    }
}

pub(crate) fn properties(path: &Path, trashed: bool) -> io::Result<Dialog> {
    let meta = fs::metadata(path)?;
    let directory = meta.is_dir();
    let kind = kind(path, directory);
    let mut fields = vec![
        ("Type".into(), kind.into()),
        (
            "Location".into(),
            path.parent().unwrap_or(path).display().to_string(),
        ),
        if directory {
            (
                "Contains".into(),
                format!("{} items", fs::read_dir(path)?.count()),
            )
        } else {
            ("Size".into(), format_bytes(meta.len()))
        },
        (
            "Modified".into(),
            files::iso_utc(
                meta.modified()?
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            )
            .replace('T', " "),
        ),
    ];
    if trashed && let Ok(origin) = files::original_path(path) {
        fields.push(("Original location".into(), origin.display().to_string()));
    }
    Ok(Dialog {
        title: basename(path),
        subtitle: Some(kind.into()),
        icon: Some(glyph(path, directory)),
        fields,
    })
}

/// The key of the file list's scroll view, a drop target.
const FILES_KEY: &str = "files";

/// The key of tab `index`, a drop target.
fn tab_key(index: usize) -> String {
    format!("tab-{index}")
}

/// The key of place row `index` (Home, the user folders, Trash, pins).
fn place_key(index: usize) -> String {
    format!("place-{index}")
}
