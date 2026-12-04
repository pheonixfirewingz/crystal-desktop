//! Start (`plan/ui_design_spec.md`, "Start menu"): a 600px glass popover
//! 8px above the taskbar with search, the pinned grid, recent files, the
//! user, and the power menu. The shell owns the search; the compositor only
//! forwards the Super tap and gives Start the keyboard while it is open.

use crate::recent::{self, RecentFile};
use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Grid, Justify, PanelBox, PressStyle, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Avatar, AvatarCache, Diagram, DiagramKind, Divider, Icon, IconButton, Label, SearchField,
    app_tile, file_icon, icon_chip, list_row, popover, section_header, tile_grid,
};

/// Longest query kept.
const MAX_QUERY: usize = 128;
/// Height of the area under the search field. Search results scroll inside
/// it, so typing never resizes Start.
const BODY_HEIGHT: f32 = 228.0;

/// Settings actions offered by search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    UseTiling,
    UseFloating,
    ChangeWallpaper,
    DoNotDisturb,
    PowerSaver,
    BlockSleep,
}

struct ActionInfo {
    action: Action,
    label: &'static str,
    detail: &'static str,
    icon: IconName,
    keywords: &'static str,
    desktop_only: bool,
}

const ACTIONS: [ActionInfo; 6] = [
    ActionInfo {
        action: Action::UseTiling,
        label: "Use tiling layout",
        detail: "Windows",
        icon: IconName::TableColumns,
        keywords: "tiling tile layout hyprland dwindle",
        desktop_only: true,
    },
    ActionInfo {
        action: Action::UseFloating,
        label: "Use floating windows",
        detail: "Windows",
        icon: IconName::Clone,
        keywords: "floating float windows layout overlap",
        desktop_only: true,
    },
    ActionInfo {
        action: Action::ChangeWallpaper,
        label: "Change wallpaper",
        detail: "Appearance follows it",
        icon: IconName::Image,
        keywords: "wallpaper background dark light theme mode appearance",
        desktop_only: false,
    },
    ActionInfo {
        action: Action::DoNotDisturb,
        label: "Do not disturb",
        detail: "Notifications",
        icon: IconName::Moon,
        keywords: "focus dnd notifications quiet silence",
        desktop_only: false,
    },
    ActionInfo {
        action: Action::PowerSaver,
        label: "Power saver",
        detail: "Power",
        icon: IconName::Leaf,
        keywords: "battery power saver energy",
        desktop_only: false,
    },
    ActionInfo {
        action: Action::BlockSleep,
        label: "Block sleep",
        detail: "Display & sleep",
        icon: IconName::Eye,
        keywords: "sleep awake caffeine inhibit screen blank stay",
        desktop_only: false,
    },
];

/// Something Start can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// An app, by index into the shell's app list.
    App(usize),
    /// A pinned taskbar item (AppImage, Flatpak, or command) not in `shell.apps`.
    Pinned(String),
    Action(Action),
    /// A recent file, by index into [`StartState::recent`].
    Recent(usize),
    /// A file search hit, by index into the search's hits.
    File(usize),
}

/// Avatar decode size in physical pixels (2× the 30px footer avatar).
const AVATAR_PIXELS: u32 = 60;

#[derive(Debug)]
pub struct StartState {
    pub query: String,
    /// Text the input method is composing, shown after the query.
    pub preedit: String,
    /// Keyboard selection; search starts on the first result.
    pub selection: Option<usize>,
    pub recent: Vec<RecentFile>,
    /// Whether Start is showing the scrollable "All apps" list.
    pub all_apps: bool,
    /// File search, when `desktop_search` is on.
    pub files: Option<crate::search::Search>,
    /// Cached profile picture for the footer avatar, refreshed when Start opens.
    pub avatar: AvatarCache,
}

impl Default for StartState {
    fn default() -> Self {
        Self {
            query: String::new(),
            preedit: String::new(),
            selection: None,
            recent: Vec::new(),
            all_apps: false,
            files: None,
            avatar: AvatarCache::new(AVATAR_PIXELS),
        }
    }
}

impl StartState {
    /// Resets the search and re-reads the recent list and profile picture as
    /// Start opens.
    pub fn open(&mut self, _compact: bool) {
        self.query.clear();
        self.preedit.clear();
        self.selection = None;
        self.all_apps = false;
        self.recent = recent::recent_files();
        self.avatar.refresh();
        if let Some(files) = &mut self.files {
            files.clear();
        }
    }

    /// Asks the file search for the current query.
    fn search_files(&mut self) {
        if let Some(files) = &mut self.files {
            files.start(&self.query);
        }
    }

    fn searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// The runnable items in display order: the pinned apps when idle, all
    /// installed apps when `all_apps` is active, or search results grouped as
    /// apps, settings actions, then recent files.
    pub fn items(&self, apps: &[crate::AppEntry], compact: bool) -> Vec<Item> {
        self.items_with_pins(apps, &[], compact)
    }

    pub fn items_with_pins(
        &self,
        apps: &[crate::AppEntry],
        pins: &[String],
        compact: bool,
    ) -> Vec<Item> {
        if self.searching() {
            let query = self.query.trim().to_lowercase();
            let mut items: Vec<Item> = crate::apps::matching_apps(apps, &query)
                .into_iter()
                .map(Item::App)
                .collect();
            for pin in pins {
                let in_apps = apps.iter().any(|app| {
                    app.id == *pin
                        || crate::taskbar::flatpak_id(pin)
                            .is_some_and(|fp| app.id.eq_ignore_ascii_case(fp))
                });
                if in_apps {
                    continue;
                }
                let label = if crate::taskbar::is_program(pin) {
                    std::path::Path::new(pin)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(pin)
                } else {
                    crate::taskbar::flatpak_id(pin).unwrap_or(pin)
                };
                if label.to_lowercase().contains(&query) || pin.to_lowercase().contains(&query) {
                    items.push(Item::Pinned(pin.clone()));
                }
            }
            items.extend(
                ACTIONS
                    .iter()
                    .filter(|info| !(info.desktop_only && compact))
                    .filter(|info| {
                        format!("{} {}", info.label, info.keywords)
                            .to_lowercase()
                            .contains(&query)
                    })
                    .map(|info| Item::Action(info.action)),
            );
            items.extend(
                self.recent
                    .iter()
                    .enumerate()
                    .filter(|(_, file)| file.name.to_lowercase().contains(&query))
                    .map(|(index, _)| Item::Recent(index)),
            );
            if let Some(files) = &self.files {
                items.extend(
                    files
                        .hits
                        .iter()
                        .enumerate()
                        .filter(|(_, hit)| !self.recent.iter().any(|r| r.path == hit.path))
                        .map(|(index, _)| Item::File(index)),
                );
            }
            return items;
        }
        if self.all_apps {
            let mut indices: Vec<usize> = (0..apps.len()).collect();
            indices.sort_by_key(|&i| apps[i].name.to_lowercase());
            return indices.into_iter().map(Item::App).collect();
        }
        let mut items: Vec<Item> = apps
            .iter()
            .enumerate()
            .filter(|(_, app)| app.id.starts_with("crystal."))
            .map(|(index, _)| Item::App(index))
            .collect();
        for pin in pins {
            if let Some(index) = apps.iter().position(|app| {
                app.id == *pin
                    || crate::taskbar::flatpak_id(pin)
                        .is_some_and(|fp| app.id.eq_ignore_ascii_case(fp))
            }) {
                let candidate = Item::App(index);
                if !items.contains(&candidate) {
                    items.push(candidate);
                }
            } else if (crate::taskbar::is_program(pin)
                && crystal_sys::fs::metadata(pin).is_ok_and(|meta| meta.is_file()))
                || crate::taskbar::flatpak_id(pin).is_some()
                || crate::taskbar::command_in_path(pin)
            {
                let candidate = Item::Pinned(pin.clone());
                if !items.contains(&candidate) {
                    items.push(candidate);
                }
            }
        }
        items
    }

    pub fn selected_item(&self, apps: &[crate::AppEntry], compact: bool) -> Option<Item> {
        self.selected_item_with_pins(apps, &[], compact)
    }

    pub fn selected_item_with_pins(
        &self,
        apps: &[crate::AppEntry],
        pins: &[String],
        compact: bool,
    ) -> Option<Item> {
        let items = self.items_with_pins(apps, pins, compact);
        match self.selection {
            Some(index) => items.get(index).cloned(),
            None if self.searching() => items.first().cloned(),
            None => None,
        }
    }

    pub fn type_char(&mut self, character: char) {
        if self.query.chars().count() < MAX_QUERY && !character.is_control() {
            self.all_apps = false;
            self.query.push(character);
            self.selection = Some(0);
            self.search_files();
        }
    }

    pub fn backspace(&mut self) {
        self.query.pop();
        self.selection = self.searching().then_some(0);
        self.search_files();
    }
}

fn action_info(action: Action) -> &'static ActionInfo {
    ACTIONS
        .iter()
        .find(|info| info.action == action)
        .unwrap_or(&ACTIONS[0])
}

/// The user's display name, read once: Start rebuilds its view on every
/// keystroke, and the account name does not change under a running session.
fn user_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(read_user_name)
}

/// The passwd full name, else the login name.
fn read_user_name() -> String {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return "Crystal user".into();
    }
    let login = std::env::var("USER").unwrap_or_default();
    let full = std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| {
            passwd.lines().find_map(|line| {
                let mut fields = line.split(':');
                (fields.next()? == login)
                    .then(|| fields.nth(3))
                    .flatten()
                    .and_then(|gecos| gecos.split(',').next())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            })
        });
    full.unwrap_or(if login.is_empty() {
        "Crystal user".into()
    } else {
        login
    })
}

fn result_row(shell: &Shell, item: Item, selected: bool) -> Node<Msg> {
    let msg = Msg::Run(item.clone());
    match item {
        Item::App(index) => {
            let app = &shell.apps[index];
            list_row(
                crate::taskbar::app_icon(shell, &app.id).view(20.0, 24.0, 28.0),
                &app.name,
                &format!("App · {}", app.kind),
                selected,
                msg,
            )
            .on_secondary(Msg::StartAppMenu(app.id.clone()))
        }
        Item::Pinned(key) => {
            let name = crate::taskbar::display_name(shell, &key);
            list_row(
                crate::taskbar::app_icon(shell, &key).view(20.0, 24.0, 28.0),
                name,
                "App · Pinned",
                selected,
                msg,
            )
            .on_secondary(Msg::StartAppMenu(key))
        }
        Item::Action(action) => {
            let info = action_info(action);
            // Layout actions show the layout diagrams, as everywhere else.
            let chip = match action {
                Action::UseTiling | Action::UseFloating => {
                    let kind = if action == Action::UseTiling {
                        DiagramKind::Tiling
                    } else {
                        DiagramKind::Floating
                    };
                    icon_chip(Node::diagram(Diagram::glyph(kind, 16, ColorToken::Text2)))
                }
                _ => file_icon(info.icon),
            };
            list_row(chip, info.label, info.detail, selected, msg)
        }
        Item::Recent(index) => {
            let file = &shell.start.recent[index];
            list_row(
                file_icon(file.icon()),
                &file.name,
                &format!("File · {}", file.folder),
                selected,
                msg,
            )
        }
        Item::File(index) => {
            let Some(hit) = shell.start.files.as_ref().and_then(|f| f.hits.get(index)) else {
                return Node::column(Column::new(Vec::new()));
            };
            let file = RecentFile {
                name: hit.name.clone(),
                folder: recent::folder_label(&hit.path),
                path: hit.path.clone(),
                directory: hit.directory,
            };
            let detail = if hit.by_contents {
                format!("Contains the words · {}", file.folder)
            } else if hit.directory {
                format!("Folder · {}", file.folder)
            } else {
                format!("File · {}", file.folder)
            };
            list_row(file_icon(file.icon()), &file.name, &detail, selected, msg)
        }
    }
}

fn nav_pill(label: &str, icon: IconName, icon_first: bool, msg: Msg) -> Node<Msg> {
    let glyph = Node::icon(
        Icon::new(icon)
            .with_size(10.0)
            .with_box_size(12.0)
            .with_color(ColorToken::Text2),
    );
    let text = Node::label(
        Label::new(label)
            .with_style(
                TextStyle::caption()
                    .with_size(12.0)
                    .with_weight(FontWeight::Medium),
            )
            .secondary(),
    );
    let children = if icon_first {
        vec![glyph, text]
    } else {
        vec![text, glyph]
    };
    Node::panel_box(
        PanelBox::new(Node::row(
            Row::new(children).with_gap(5.0).with_align(Align::Center),
        ))
        .pressable(PressStyle::Field)
        .with_radii(Radii::uniform(8.0))
        .with_padding(Insets::xy(8.0, 4.0)),
    )
    .on_click(msg)
}

fn idle_body(shell: &Shell, compact: bool) -> Node<Msg> {
    let pinned = shell.start_items();
    let tiles = pinned
        .iter()
        .enumerate()
        .filter_map(|(position, item)| match item {
            Item::App(index) => {
                let app = &shell.apps[*index];
                let icon = crate::taskbar::app_icon(shell, &app.id);
                Some(
                    app_tile(
                        &icon,
                        &app.name,
                        shell.start.selection == Some(position),
                        Msg::Run(item.clone()),
                    )
                    .on_secondary(Msg::StartAppMenu(app.id.clone())),
                )
            }
            Item::Pinned(key) => {
                let icon = crate::taskbar::app_icon(shell, key);
                let name = crate::taskbar::display_name(shell, key);
                Some(
                    app_tile(
                        &icon,
                        name,
                        shell.start.selection == Some(position),
                        Msg::Run(item.clone()),
                    )
                    .on_secondary(Msg::StartAppMenu(key.clone())),
                )
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let count = tiles.len();
    let has_more_apps = shell.apps.iter().enumerate().any(|(index, _)| {
        !pinned
            .iter()
            .any(|item| matches!(item, Item::App(i) if *i == index))
    });
    let header = if has_more_apps {
        Node::row(
            Row::new(vec![
                Node::label(Label::new("Pinned").with_style(TextStyle::label())).grow(1.0),
                nav_pill(
                    "All apps",
                    IconName::ChevronRight,
                    false,
                    Msg::StartAllApps(true),
                ),
            ])
            .with_align(Align::Center),
        )
    } else {
        section_header(
            "Pinned",
            Some(&format!("{count} app{}", if count == 1 { "" } else { "s" })),
        )
    };
    let recent = shell
        .start
        .recent
        .iter()
        .enumerate()
        .map(|(index, file)| {
            list_row(
                file_icon(file.icon()),
                &file.name,
                &file.folder,
                false,
                Msg::Run(Item::Recent(index)),
            )
        })
        .collect::<Vec<_>>();
    let mut children = vec![header, tile_grid(if compact { 4 } else { 6 }, tiles)];
    if !recent.is_empty() {
        children.push(section_header("Recent", None).padding(Insets::new(4.0, 0.0, 0.0, 0.0)));
        children.push(Node::grid(
            Grid::fixed(if compact { 1 } else { 2 }, recent).with_gap(4.0),
        ));
    }
    let column = Node::column(Column::new(children));
    if compact || count > 6 {
        Node::scroll(Scroll::vertical(column))
    } else {
        column
    }
}

fn all_apps_body(shell: &Shell) -> Node<Msg> {
    let items = shell.start_items();
    let count = items.len();
    let header = Node::row(
        Row::new(vec![
            Node::row(
                Row::new(vec![
                    Node::label(Label::new("All apps").with_style(TextStyle::label())),
                    Node::label(
                        Label::new(format!("{count} app{}", if count == 1 { "" } else { "s" }))
                            .with_style(TextStyle::caption().with_size(12.0))
                            .secondary(),
                    ),
                ])
                .with_gap(8.0)
                .with_align(Align::End),
            )
            .grow(1.0),
            nav_pill(
                "Back",
                IconName::ChevronLeft,
                true,
                Msg::StartAllApps(false),
            ),
        ])
        .with_align(Align::Center),
    );
    let rows = items
        .into_iter()
        .enumerate()
        .map(|(index, item)| result_row(shell, item, shell.start.selection == Some(index)))
        .collect();
    Node::column(
        Column::new(vec![
            header,
            Node::scroll(Scroll::vertical(Node::column(
                Column::new(rows).with_gap(2.0),
            )))
            .grow(1.0)
            .fill_width(),
        ])
        .with_gap(8.0),
    )
}

fn search_body(shell: &Shell, _compact: bool) -> Node<Msg> {
    let items = shell.start_items();
    if items.is_empty() {
        return Node::label(
            Label::new(format!("Nothing matches “{}”.", shell.start.query.trim())).secondary(),
        )
        .padding(Insets::xy(10.0, 12.0));
    }
    let selection = shell.start.selection.unwrap_or(0);
    let rows = items
        .into_iter()
        .enumerate()
        .map(|(index, item)| result_row(shell, item, index == selection))
        .collect();
    Node::scroll(Scroll::vertical(Node::column(
        Column::new(rows).with_gap(2.0),
    )))
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let compact = shell.compact();
    let search = Node::search_field(
        SearchField::new(
            format!("{}{}", shell.start.query, shell.start.preedit),
            "Search apps, settings and files",
        )
        .focused(true),
    );
    let body = if shell.start.searching() {
        search_body(shell, compact)
    } else if shell.start.all_apps {
        all_apps_body(shell)
    } else {
        idle_body(shell, compact)
    }
    .height_px(BODY_HEIGHT)
    .fill_width();
    let name = user_name();
    let footer = Node::column(Column::new(vec![
        Node::divider(Divider::horizontal()),
        Node::row(
            Row::new(vec![
                Node::row(
                    Row::new(vec![
                        Node::avatar(
                            Avatar::new(name, 30.0).with_image(shell.start.avatar.image()),
                        ),
                        Node::label(
                            Label::new(name)
                                .with_style(TextStyle::body().with_weight(FontWeight::Medium)),
                        ),
                    ])
                    .with_gap(10.0)
                    .with_align(Align::Center),
                ),
                Node::icon_button(
                    IconButton::new(IconName::PowerOff, "Power options")
                        .with_icon_size(14.0)
                        .on_click(Msg::StartPower),
                ),
            ])
            .with_align(Align::Center)
            .with_justify(Justify::SpaceBetween)
            .with_padding(Insets::xy(20.0, 10.0)),
        )
        .fill_width(),
    ]));
    let content = Node::column(Column::new(vec![
        Node::column(
            Column::new(vec![search, body])
                .with_gap(16.0)
                .with_padding(Insets::new(20.0, 20.0, 16.0, 20.0)),
        ),
        footer,
    ]));
    Node::column(
        Column::new(vec![popover(content, 0.0).fill_width()]).with_padding(Insets::new(
            SHADOW_TOP as f32,
            SHADOW_SIDE as f32,
            SHADOW_BOTTOM as f32,
            SHADOW_SIDE as f32,
        )),
    )
}
