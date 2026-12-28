use super::{Action, Lattice, Layout, Msg, NewItem, SortBy, Target, view::basename};
use crystal_ui::{
    icon::IconName as I,
    widgets::{MenuAction, MenuItem, MenuSpec},
};

fn row(label: &str, icon: I, msg: Msg) -> MenuItem<Msg> {
    MenuAction::new(label, Some(icon), msg).into()
}

fn submenu(label: &str, glyph: I, items: Vec<MenuItem<Msg>>) -> MenuItem<Msg> {
    MenuItem::Submenu {
        label: label.into(),
        glyph: Some(glyph),
        items,
    }
}

impl Lattice {
    pub(crate) fn menu_spec(&self, target: Target) -> MenuSpec<Msg> {
        let action = Msg::Action;
        if let Some(desk) = self.desktop.as_ref()
            && target == Target::Background
        {
            return self.desktop_menu(desk);
        }
        let shortcut = matches!(target, Target::Shortcut(_));
        match target {
            Target::Item(path) => {
                let directory = super::listing::is_directory(&path);
                let properties = row(
                    "Properties",
                    I::CircleInfo,
                    action(Action::Properties(path.clone())),
                );
                let icon = self.small_glyph(&path, directory);
                if self.in_trash() {
                    return MenuSpec::new(vec![
                        row(
                            "Restore",
                            I::RotateLeft,
                            action(Action::Restore(path.clone())),
                        ),
                        MenuAction::new(
                            "Delete forever",
                            Some(I::TrashCan),
                            action(Action::Delete(path.clone())),
                        )
                        .destructive()
                        .into(),
                        properties,
                    ])
                    .with_header(basename(&path), icon);
                }
                let mut rows = vec![row("Open", icon, action(Action::Open(path.clone())))];
                if directory {
                    rows.extend([row(
                        "Open in new window",
                        I::WindowRestore,
                        action(Action::Launch("crystal-lattice", path.clone())),
                    )]);
                    if self.desktop.is_none() {
                        rows.push(row(
                            "Open in new tab",
                            I::Plus,
                            Msg::NewTab(Some(path.clone())),
                        ));
                    }
                }
                let picture = !directory
                    && path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            crystal_renderer::PictureFormat::EXTENSIONS
                                .iter()
                                .any(|known| known.eq_ignore_ascii_case(ext))
                        });
                let mut open_with = Vec::new();
                if picture {
                    open_with.push(row(
                        "Opal",
                        I::Image,
                        action(Action::Launch("crystal-opal", path.clone())),
                    ));
                }
                open_with.push(if directory {
                    row(
                        "Lattice",
                        I::Folder,
                        action(Action::Launch("crystal-lattice", path.clone())),
                    )
                } else {
                    row(
                        "Beryl",
                        I::PenToSquare,
                        action(Action::Launch("crystal-beryl", path.clone())),
                    )
                });
                open_with.push(row(
                    "Onyx",
                    I::Terminal,
                    action(Action::Launch("crystal-onyx", path.clone())),
                ));
                rows.push(submenu("Open with", I::Folder, open_with));
                if !directory && super::archive::kind_of(&path).is_some() {
                    rows.push(row(
                        "Extract here",
                        I::FileZipper,
                        action(Action::Extract(path.clone())),
                    ));
                }
                rows.extend([
                    row(
                        "Compress…",
                        I::FileZipper,
                        action(Action::Zip(path.clone())),
                    ),
                    row("Copy path", I::Link, action(Action::CopyPath(path.clone()))),
                ]);
                if directory {
                    let label = if self.pins.contains(&path) {
                        "Remove from Places"
                    } else {
                        "Add to Places"
                    };
                    rows.push(row(label, I::Star, action(Action::Pin(path.clone()))));
                } else if self.taskbar_pinned(&path)
                    || crystal_ui::runner::find(self.config.current(), &path).is_some()
                {
                    let label = if self.taskbar_pinned(&path) {
                        "Unpin from taskbar"
                    } else {
                        "Pin to taskbar"
                    };
                    rows.push(row(
                        label,
                        I::Star,
                        action(Action::PinTaskbar(path.clone())),
                    ));
                }
                // Icons in the desktop grid (not placed freely) keep an order.
                if let Some(desk) = self.desktop.as_ref()
                    && desk.in_grid(&path, self.config.current().desktop_snap_to_grid)
                    && let Some((index, count)) = self.desktop_slot(&path)
                {
                    use super::desktop::Action as D;
                    if index > 0 {
                        rows.push(row(
                            "Move earlier",
                            I::ChevronLeft,
                            Msg::Desktop(D::Step(path.clone(), -1)),
                        ));
                    }
                    if index + 1 < count {
                        rows.push(row(
                            "Move later",
                            I::ChevronRight,
                            Msg::Desktop(D::Step(path.clone(), 1)),
                        ));
                    }
                }
                rows.push(properties);
                let mut spec = MenuSpec::new(rows).with_header(basename(&path), icon);
                spec.strip = vec![
                    MenuAction::new("Cut", Some(I::Scissors), action(Action::Cut(path.clone())))
                        .with_shortcut("Ctrl+X"),
                    MenuAction::new("Copy", Some(I::Copy), action(Action::Copy(path.clone())))
                        .with_shortcut("Ctrl+C"),
                    MenuAction::new(
                        "Rename",
                        Some(I::PenToSquare),
                        action(Action::Rename(path.clone())),
                    )
                    .with_shortcut("F2"),
                    MenuAction::new("Delete", Some(I::TrashCan), action(Action::Trash(path)))
                        .with_shortcut("Delete")
                        .destructive(),
                ];
                for item in &mut spec.strip {
                    item.in_strip = true;
                }
                spec
            }
            Target::Place(path) | Target::Shortcut(path) => {
                let mut rows = vec![
                    row(
                        "Open",
                        I::Folder,
                        if shortcut {
                            Msg::Open(path.clone())
                        } else {
                            Msg::Go(path.clone())
                        },
                    ),
                    row(
                        "Open in new window",
                        I::WindowRestore,
                        action(Action::Launch("crystal-lattice", path.clone())),
                    ),
                ];
                if !shortcut && self.desktop.is_none() {
                    rows.push(row(
                        "Open in new tab",
                        I::Plus,
                        Msg::NewTab(Some(path.clone())),
                    ));
                }
                if self.pins.contains(&path) {
                    rows.push(row(
                        "Remove from Places",
                        I::Star,
                        action(Action::Pin(path.clone())),
                    ));
                }
                if path == self.trash {
                    rows.push(empty_trash());
                }
                rows.push(row(
                    "Properties",
                    I::CircleInfo,
                    action(Action::Properties(path.clone())),
                ));
                MenuSpec::new(rows).with_header(self.place_name(&path), I::Folder)
            }
            Target::Background => {
                let mut paste = MenuAction::new(
                    self.clipboard.as_ref().map_or_else(
                        || "Paste".into(),
                        |clip| format!("Paste “{}”", basename(&clip.path)),
                    ),
                    Some(I::Paste),
                    action(Action::Paste),
                )
                .with_shortcut("Ctrl+V");
                paste.disabled = self.clipboard.is_none() || self.in_trash();
                let mut new = vec![
                    row("Folder", I::FolderPlus, Msg::New(NewItem::Folder)),
                    row("Text file", I::FileCirclePlus, Msg::New(NewItem::TextFile)),
                ];
                if self.in_trash() {
                    for item in &mut new {
                        if let MenuItem::Action(action) = item {
                            action.disabled = true;
                        }
                    }
                }
                let mut rows = vec![
                    submenu(
                        "View",
                        I::TableCellsLarge,
                        view_items(self.layout, self.show_hidden),
                    ),
                    submenu(
                        "Sort by",
                        I::ArrowDownAZ,
                        vec![
                            checked(
                                "Name",
                                I::ArrowDownAZ,
                                Msg::Sort(SortBy::Name),
                                self.sort_by == SortBy::Name,
                            ),
                            checked(
                                "Date modified",
                                I::Clock,
                                Msg::Sort(SortBy::Modified),
                                self.sort_by == SortBy::Modified,
                            ),
                        ],
                    ),
                    submenu("New", I::Plus, new),
                    paste.into(),
                ];
                if self.in_trash() {
                    rows.push(empty_trash());
                }
                rows.extend([
                    row(
                        "Open terminal here",
                        I::Terminal,
                        action(Action::Launch("crystal-onyx", self.path().into())),
                    ),
                    row(
                        "Properties",
                        I::CircleInfo,
                        action(Action::Properties(self.path().into())),
                    ),
                ]);
                MenuSpec::new(rows)
            }
        }
    }
}

fn empty_trash() -> MenuItem<Msg> {
    MenuAction::new(
        "Empty Trash",
        Some(I::TrashCan),
        Msg::Action(Action::EmptyTrash),
    )
    .destructive()
    .into()
}

fn checked(label: &str, icon: I, msg: Msg, checked: bool) -> MenuItem<Msg> {
    let mut item = MenuAction::new(label, Some(icon), msg);
    item.checked = checked;
    item.into()
}

fn show_hidden_item(shown: bool) -> MenuItem<Msg> {
    let mut item =
        MenuAction::new("Show hidden files", Some(I::Eye), Msg::ShowHidden).with_shortcut("Ctrl+H");
    item.checked = shown;
    item.into()
}

fn view_items(layout: Layout, show_hidden: bool) -> Vec<MenuItem<Msg>> {
    vec![
        checked(
            "Grid",
            I::Grip,
            Msg::Layout(Layout::Grid),
            layout == Layout::Grid,
        ),
        checked(
            "List",
            I::List,
            Msg::Layout(Layout::List),
            layout == Layout::List,
        ),
        MenuItem::Separator,
        show_hidden_item(show_hidden),
    ]
}

fn desktop_view_items(
    icon_size: super::desktop::IconSize,
    shown: bool,
    snap: bool,
    show_hidden: bool,
) -> Vec<MenuItem<Msg>> {
    use super::desktop::{Action as D, IconSize};
    let desk = Msg::Desktop;
    vec![
        checked(
            "Large icons",
            I::Grip,
            desk(D::Size(IconSize::Large)),
            icon_size == IconSize::Large,
        ),
        checked(
            "Medium icons",
            I::Grip,
            desk(D::Size(IconSize::Medium)),
            icon_size == IconSize::Medium,
        ),
        checked(
            "Small icons",
            I::Grip,
            desk(D::Size(IconSize::Small)),
            icon_size == IconSize::Small,
        ),
        MenuItem::Separator,
        checked("Show desktop icons", I::Eye, desk(D::Show), shown),
        checked("Snap to grid", I::Grip, desk(D::Snap), snap),
        show_hidden_item(show_hidden),
    ]
}

impl Lattice {
    fn desktop_menu(&self, desktop: &super::desktop::Desktop) -> MenuSpec<Msg> {
        use super::desktop::Action as D;
        let layout = desktop.layout;
        let snap = self.config.current().desktop_snap_to_grid;
        let desk = Msg::Desktop;
        let action = Msg::Action;
        let mut paste = MenuAction::new(
            self.clipboard.as_ref().map_or_else(
                || "Paste".into(),
                |clip| format!("Paste “{}”", basename(&clip.path)),
            ),
            Some(I::Paste),
            action(Action::Paste),
        );
        paste.disabled = self.clipboard.is_none();
        let mut rows = vec![
            submenu(
                "View",
                I::TableCellsLarge,
                desktop_view_items(desktop.size, desktop.shown, snap, self.show_hidden),
            ),
            submenu(
                "Sort by",
                I::ArrowDownAZ,
                vec![
                    checked(
                        "Name",
                        I::ArrowDownAZ,
                        Msg::Sort(SortBy::Name),
                        !desktop.custom && self.sort_by == SortBy::Name,
                    ),
                    checked(
                        "Date modified",
                        I::Clock,
                        Msg::Sort(SortBy::Modified),
                        !desktop.custom && self.sort_by == SortBy::Modified,
                    ),
                    {
                        let mut custom = MenuAction::new("Custom", Some(I::Grip), desk(D::Custom));
                        custom.checked = desktop.custom;
                        custom.disabled = !desktop.has_order();
                        custom.into()
                    },
                ],
            ),
            submenu(
                "New",
                I::Plus,
                vec![
                    row("Folder", I::FolderPlus, Msg::New(NewItem::Folder)),
                    row("Text file", I::FileCirclePlus, Msg::New(NewItem::TextFile)),
                ],
            ),
            paste.into(),
            row(
                "Open terminal",
                I::Terminal,
                action(Action::Launch("crystal-onyx", self.path().into())),
            ),
            row(
                "Open files",
                I::Folder,
                action(Action::Launch("crystal-lattice", self.home.clone())),
            ),
        ];
        if !self.breakpoint.is_compact() {
            rows.push(row(
                if layout == 0 {
                    "Switch to floating"
                } else {
                    "Switch to tiling"
                },
                I::TableColumns,
                desk(D::Layout(1 - layout)),
            ));
        }
        rows.extend([
            row("Change wallpaper", I::Image, desk(D::Settings("wallpaper"))),
            row("Display settings", I::Display, desk(D::Settings("display"))),
            row("Personalize", I::Gear, desk(D::Settings("appearance"))),
        ]);
        MenuSpec::new(rows).with_header("Desktop", I::Display)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_hidden(items: &[MenuItem<Msg>]) -> &MenuAction<Msg> {
        items
            .iter()
            .find_map(|item| match item {
                MenuItem::Action(action) if action.label == "Show hidden files" => Some(action),
                _ => None,
            })
            .expect("Show hidden files menu item")
    }

    #[test]
    fn view_menus_include_show_hidden_files_toggle() {
        let hidden_off = view_items(Layout::Grid, false);
        let item = find_hidden(&hidden_off);
        assert!(!item.checked);
        assert_eq!(item.shortcut.as_deref(), Some("Ctrl+H"));
        assert_eq!(item.msg, Msg::ShowHidden);

        let hidden_on = view_items(Layout::List, true);
        assert!(find_hidden(&hidden_on).checked);

        let desktop_on = desktop_view_items(crate::desktop::IconSize::Medium, true, false, true);
        let desktop_item = find_hidden(&desktop_on);
        assert!(desktop_item.checked);
        assert_eq!(desktop_item.msg, Msg::ShowHidden);
    }
}
