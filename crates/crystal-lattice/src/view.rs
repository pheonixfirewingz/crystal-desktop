use super::{Entry, Lattice, Msg, Target, files};
use crystal_sys::fs;
use crystal_ui::{
    ViewCx,
    geom::{Insets, Point, Radii},
    icon::IconName as I,
    layout::{Align, Column, Justify, PanelBox, PressStyle, Row, Scroll, Stack},
    text::TextStyle,
    theme::{ColorToken as C, WidgetGlass},
    tree::Node,
    widgets::{
        Breadcrumb, Dialog, GridView, Icon, IconButton, Label, ListView, Prompt, SubGroup, TabItem,
        Tabs, empty_state, folder_icon,
    },
};
use std::{io, path::Path, time::UNIX_EPOCH};

pub fn basename(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn glyph(path: &Path, directory: bool) -> I {
    if directory {
        return I::Folder;
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("png" | "jpg" | "jpeg" | "svg" | "webp") => I::Image,
        Some("zip" | "gz" | "tar") => I::FileZipper,
        Some("txt" | "md") => I::FileLines,
        _ => I::File,
    }
}

fn label(text: impl Into<String>) -> Node<Msg> {
    Node::label(Label::new(text).ellipsis(true))
}

fn icon(name: I, size: f32, color: C) -> Node<Msg> {
    Node::icon(
        Icon::new(name)
            .with_size(size)
            .with_box_size(size)
            .with_color(color),
    )
}

fn button(name: I, title: &str, size: f32, msg: Msg) -> Node<Msg> {
    Node::icon_button(IconButton::new(name, title).with_size(size)).on_click(msg)
}

impl Lattice {
    /// The glyph an XDG user directory draws on its folder.
    pub fn emblem(&self, path: &Path) -> Option<I> {
        self.user_dirs
            .iter()
            .find(|(_, dir)| dir == path)
            .map(|(dir, _)| dir.glyph())
    }

    /// [`glyph`], with a user directory's own glyph in place of the folder
    /// where an emblem would be too small (lists, menus, Places).
    pub fn small_glyph(&self, path: &Path, directory: bool) -> I {
        directory
            .then(|| self.emblem(path))
            .flatten()
            .unwrap_or_else(|| glyph(path, directory))
    }

    pub fn place_name(&self, path: &Path) -> String {
        if path == self.home {
            "Home".into()
        } else if path == self.trash {
            "Trash".into()
        } else {
            basename(path)
        }
    }

    fn places(&self, compact: bool) -> Node<Msg> {
        let mut rows = vec![Node::label(
            Label::new("Places")
                .secondary()
                .with_style(TextStyle::caption()),
        )];
        // Home, the XDG user directories that exist, Trash, then pins.
        let places = std::iter::once((self.home.clone(), I::House))
            .chain(
                self.user_dirs
                    .iter()
                    .map(|(dir, path)| (path.clone(), dir.glyph())),
            )
            .chain(std::iter::once((self.trash.clone(), I::TrashCan)));
        for (index, (path, glyph)) in places
            .chain(self.pins.iter().cloned().map(|p| (p, I::Star)))
            .enumerate()
        {
            let selected = path == self.path();
            let color = if selected { C::OnAccent } else { C::Text };
            let point = Point::new(28.0, 42.0 + index as f32 * 32.0);
            let msg = Msg::Context(Target::Place(path.clone()), point);
            let mut row = Node::panel_box(
                PanelBox::new(Node::row(
                    Row::new(vec![
                        icon(glyph, 16.0, color),
                        Node::label(
                            Label::new(self.place_name(&path))
                                .with_color(color)
                                .ellipsis(true),
                        ),
                    ])
                    .with_gap(10.0)
                    .with_align(Align::Center),
                ))
                .with_padding(Insets::xy(8.0, 0.0))
                .with_radii(Radii::uniform(8.0))
                .pressable(if selected {
                    PressStyle::Accent
                } else {
                    PressStyle::Hover
                }),
            )
            .fill_width()
            .height_px(if compact { 44.0 } else { 32.0 })
            .on_click(Msg::Go(path))
            .on_secondary(msg.clone());
            if compact {
                row = row.on_long_press(msg);
            }
            rows.push(row);
        }
        Node::scroll(Scroll::vertical(Node::column(
            Column::new(rows).with_padding(Insets::new(12.0, 8.0, 8.0, 8.0)),
        )))
        .fill_width()
        .fill_height()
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
        let editing = self.rename.as_ref().filter(|(p, _)| p == &entry.path);
        let cut = self
            .clipboard
            .as_ref()
            .is_some_and(|(p, cut)| *cut && p == &entry.path);
        let opacity = if cut { 0.5 } else { 1.0 };
        let image = if entry.directory && self.grid {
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
                    .with_size(if self.grid { 36.0 } else { 16.0 })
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
            |(_, edit)| edit.view::<Msg>().on_click(Msg::Inside),
        );
        let content = if self.grid {
            Node::column(
                Column::new(vec![image, name])
                    .with_align(Align::Center)
                    .with_gap(6.0),
            )
        } else {
            Node::row(
                Row::new(vec![
                    image,
                    name.grow(1.0),
                    label(date(entry)).width_px(if compact { 92.0 } else { 116.0 }),
                    label(if entry.directory {
                        "File folder"
                    } else {
                        "File"
                    })
                    .width_px(64.0),
                ])
                .with_gap(8.0)
                .with_align(Align::Center),
            )
        };
        let select = if compact {
            Msg::Open(entry.path.clone())
        } else {
            Msg::Select(Some(entry.path.clone()))
        };
        let msg = Msg::Context(Target::Item(entry.path.clone()), Point::new(220.0, 94.0));
        let mut node = Node::panel_box(
            PanelBox::new(content)
                .with_padding(Insets::all(6.0))
                .with_radii(Radii::uniform(12.0))
                .pressable(PressStyle::Selection)
                .selected(self.selected.as_ref() == Some(&entry.path)),
        )
        .key(format!("file-{index}-{}", entry.name))
        .fill_width()
        .height_px(if self.grid { 88.0 } else { 34.0 })
        .on_click(if editing.is_some() {
            Msg::Inside
        } else if self.in_trash() {
            Msg::Select(Some(entry.path.clone()))
        } else {
            select
        })
        .on_secondary(msg.clone());
        if !self.in_trash() && editing.is_none() {
            node = node.on_double_click(Msg::Open(entry.path.clone()));
            if entry.directory {
                node = node.on_middle(Msg::NewTab(Some(entry.path.clone())));
            }
        }
        if compact {
            node = node.on_long_press(msg);
        }
        node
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
                items.push(button(I::Plus, "New folder", 32.0, Msg::New(true)));
            }
            Node::row(Row::new(items).with_gap(8.0).with_align(Align::Center))
                .height_px(44.0)
                .fill_width()
        };
        let folders = self.entries.partition_point(|e| e.directory);
        let mut groups = Vec::new();
        let columns = if self.grid {
            ((width - 37.0 + 4.0) / 104.0).floor().max(1.0) as usize
        } else {
            1
        };
        let row_height = if self.grid { 92.0 } else { 36.0 };
        let extents = [(0, folders), (folders, self.entries.len())];
        let mut cursor = 8.0;
        let mut group_count = 0;
        let mut offset = self.scroll;
        let visible_height = height.max(0.0);
        for (group, (start, end)) in extents.into_iter().enumerate() {
            if start == end {
                continue;
            }
            cursor += 30.0 + if group_count > 0 { 2.0 } else { 0.0 };
            group_count += 1;
            if !self.collapsed[group] {
                cursor += 2.0;
                if let Some(path) = &self.reveal
                    && let Some(index) = self.entries[start..end]
                        .iter()
                        .position(|entry| &entry.path == path)
                {
                    let top = cursor + (index / columns) as f32 * row_height;
                    offset = offset.max(top + row_height - visible_height).min(top);
                }
                cursor += (end - start).div_ceil(columns) as f32 * row_height;
            }
        }
        offset = offset.clamp(0.0, (cursor + 8.0 - visible_height).max(0.0));
        cursor = 8.0;
        group_count = 0;
        for (group, (start, end)) in extents.into_iter().enumerate() {
            if start == end {
                continue;
            }
            cursor += 30.0 + if group_count > 0 { 2.0 } else { 0.0 };
            group_count += 1;
            let content = (!self.collapsed[group]).then(|| {
                cursor += 2.0;
                let row_count = (end - start).div_ceil(columns);
                let row_at = |y: f32| ((y - cursor) / row_height).floor().max(0.0) as usize;
                let first = row_at(offset).saturating_sub(1).min(row_count);
                let last = (row_at(offset + visible_height) + 2).min(row_count);
                let items = (start + first * columns..(start + last * columns).min(end))
                    .map(|i| self.item(&self.entries[i], i, compact))
                    .collect();
                cursor += row_count as f32 * row_height;
                let rows = if self.grid {
                    GridView::fixed(items, columns)
                } else {
                    ListView::build(items)
                };
                Node::column(Column::new(vec![
                    empty_space(first as f32 * row_height),
                    rows.height_px((last - first) as f32 * row_height),
                    empty_space((row_count - last) as f32 * row_height),
                ]))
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
            let (icon, text) = if self.in_trash() {
                (I::TrashCan, "Trash is empty")
            } else {
                (I::Folder, "This folder is empty")
            };
            Node::column(
                Column::new(vec![empty_state(icon, text)])
                    .with_align(Align::Center)
                    .with_justify(Justify::Center),
            )
            .key("files-empty")
        } else {
            let items = Node::panel_box(
                PanelBox::new(ListView::build(groups))
                    .with_background(C::WindowPanel)
                    .with_padding(Insets::all(8.0))
                    .with_border(C::Edge)
                    .with_radii(Radii::uniform(14.0)),
            )
            .fill_width();
            Node::scroll(Scroll::vertical(items).with_offset(offset))
                .key("files")
                .on_scroll_position(Msg::Scroll)
        }
        .grow(1.0)
        .fill_width()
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
        }
        Node::panel_box(
            PanelBox::new(Node::column(Column::new(page).with_gap(8.0)))
                .with_glass(WidgetGlass::Page)
                .with_padding(Insets::new(4.0, 12.0, 12.0, 12.0)),
        )
        .grow(1.0)
        .fill_height()
    }

    pub fn content(&self, cx: &ViewCx<'_, Msg>) -> Node<Msg> {
        let compact = cx.is_compact();
        let viewport = cx.viewport();
        let mut rows = Vec::new();
        let tabs = Tabs::attached(
            self.tabs
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    TabItem::new(format!("tab-{i}"), self.place_name(p), Msg::Tab(i))
                        .on_close(Msg::CloseTab(i))
                })
                .collect(),
            self.active,
        )
        .on_new(Msg::NewTab(None));
        let tabs = tabs.build(cx.breakpoint());
        let tab_height = if tabs.is_some() {
            Tabs::<Msg>::bar_height(cx.breakpoint())
        } else {
            0.0
        };
        rows.extend(tabs);
        let mut body = Vec::new();
        let sidebar = if compact { 0.0 } else { 180.0 };
        if !compact {
            body.push(
                Node::panel_box(PanelBox::new(self.places(false)).with_glass(WidgetGlass::Sidebar))
                    .width_px(sidebar)
                    .fill_height(),
            );
            body.push(
                Node::panel_box(
                    PanelBox::new(Node::column(Column::new(vec![]))).with_background(C::Edge),
                )
                .width_px(1.0)
                .fill_height(),
            );
        }
        body.push(self.page(
            compact,
            viewport.width - sidebar,
            viewport.height - tab_height - 68.0 - if self.status.is_some() { 24.0 } else { 0.0 },
        ));
        rows.push(
            Node::row(Row::new(body).with_align(Align::Stretch))
                .grow(1.0)
                .fill_width(),
        );
        let base = Node::column(Column::new(rows)).fill_height().fill_width();
        let mut layers = vec![base];
        if compact {
            layers.push(
                Node::column(Column::new(vec![]))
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
        Node::stack(Stack::new(layers).with_align(Align::Start, Align::Start))
            .fill_width()
            .fill_height()
    }

    /// The first-run question for a program.
    pub fn run_prompt(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let (path, runner) = self.confirm_run.as_ref()?;
        let name = basename(path);
        let with = match runner.as_str() {
            "AppImage" => "This app".to_owned(),
            runner => format!("This app runs with {runner}. It"),
        };
        Some(
            Prompt {
                title: format!("Run \u{201c}{name}\u{201d}?"),
                message: Some(format!(
                    "{with} has not run before. It can use your files and the \
                     network like any app you start. Run it only if you trust \
                     where it came from."
                )),
                icon: Some(I::ShieldHalved),
                field: None,
                confirm: Some(("Run".into(), Msg::Run)),
                cancel: ("Cancel".into(), Msg::Dismiss),
                inside: Msg::Inside,
            }
            .view(cx.viewport(), cx.breakpoint()),
        )
    }
}

fn empty_space(height: f32) -> Node<Msg> {
    Node::column(Column::new(vec![])).height_px(height)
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

pub fn properties(path: &Path, trashed: bool) -> io::Result<Dialog> {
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
            ("Size".into(), files::format_size(meta.len()))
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
