//! Start (`plan/ui_design_spec.md`, "Start menu"): a 600px glass popover
//! 8px above the taskbar with search, the pinned grid, recent files, the
//! user, and the power menu. The shell owns the search; the compositor only
//! forwards the Super tap and gives Start the keyboard while it is open.

use crate::recent::{self, RecentFile};
use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_ui::geom::Insets;
use crystal_ui::icon::{IconName, app_glyph};
use crystal_ui::layout::{Align, Column, Grid, Justify, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Avatar, Diagram, DiagramKind, Divider, IconButton, Label, SearchField, app_tile, file_icon,
    icon_chip, list_row, popover, section_header, tile_grid,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// An app, by index into the shell's app list.
    App(usize),
    Action(Action),
    /// A recent file, by index into [`StartState::recent`].
    Recent(usize),
}

#[derive(Debug, Default)]
pub struct StartState {
    pub query: String,
    /// Keyboard selection; search starts on the first result.
    pub selection: Option<usize>,
    pub recent: Vec<RecentFile>,
}

impl StartState {
    /// Resets the search and re-reads the recent list as Start opens.
    pub fn open(&mut self, _compact: bool) {
        self.query.clear();
        self.selection = None;
        self.recent = recent::recent_files();
    }

    fn searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// The runnable items in display order: the pinned apps when idle, or
    /// the results grouped as apps, settings actions, then recent files.
    pub fn items(&self, apps: &[crate::AppEntry], compact: bool) -> Vec<Item> {
        if !self.searching() {
            return apps
                .iter()
                .enumerate()
                .filter(|(_, app)| app.id.starts_with("crystal."))
                .map(|(index, _)| Item::App(index))
                .collect();
        }
        let query = self.query.trim().to_lowercase();
        let mut items: Vec<Item> = crate::apps::matching_apps(apps, &query)
            .into_iter()
            .map(Item::App)
            .collect();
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
        items
    }

    pub fn selected_item(&self, apps: &[crate::AppEntry], compact: bool) -> Option<Item> {
        let items = self.items(apps, compact);
        match self.selection {
            Some(index) => items.get(index).copied(),
            None if self.searching() => items.first().copied(),
            None => None,
        }
    }

    pub fn type_char(&mut self, character: char) {
        if self.query.chars().count() < MAX_QUERY && !character.is_control() {
            self.query.push(character);
            self.selection = Some(0);
        }
    }

    pub fn backspace(&mut self) {
        self.query.pop();
        self.selection = self.searching().then_some(0);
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
    let msg = Msg::Run(item);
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
    }
}

fn idle_body(shell: &Shell, compact: bool) -> Node<Msg> {
    let pinned = shell.start.items(&shell.apps, compact);
    let tiles = pinned
        .iter()
        .enumerate()
        .filter_map(|(position, item)| {
            let Item::App(index) = *item else {
                return None;
            };
            let app = &shell.apps[index];
            let (glyph, color) = app_glyph(&app.id);
            Some(
                app_tile(
                    glyph,
                    color,
                    &app.name,
                    shell.start.selection == Some(position),
                    Msg::Run(*item),
                )
                .on_secondary(Msg::StartAppMenu(app.id.clone())),
            )
        })
        .collect::<Vec<_>>();
    let count = tiles.len();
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
    let mut children = vec![
        section_header(
            "Pinned",
            Some(&format!("{count} app{}", if count == 1 { "" } else { "s" })),
        ),
        tile_grid(if compact { 4 } else { 6 }, tiles),
    ];
    if !recent.is_empty() {
        children.push(section_header("Recent", None).padding(Insets::new(4.0, 0.0, 0.0, 0.0)));
        children.push(Node::grid(
            Grid::fixed(if compact { 1 } else { 2 }, recent).with_gap(4.0),
        ));
    }
    Node::column(Column::new(children))
}

fn search_body(shell: &Shell, compact: bool) -> Node<Msg> {
    let items = shell.start.items(&shell.apps, compact);
    if items.is_empty() {
        return Node::label(
            Label::new(format!("Nothing matches “{}”.", shell.start.query.trim())).secondary(),
        )
        .padding(Insets::xy(10.0, 12.0));
    }
    let selection = shell.start.selection.unwrap_or(0);
    let rows = items
        .iter()
        .enumerate()
        .map(|(index, item)| result_row(shell, *item, index == selection))
        .collect();
    Node::scroll(Scroll::vertical(Node::column(
        Column::new(rows).with_gap(2.0),
    )))
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let compact = shell.compact();
    let search = Node::search_field(
        SearchField::new(&shell.start.query, "Search apps, settings and files").focused(true),
    );
    let body = if shell.start.searching() {
        search_body(shell, compact)
    } else if compact {
        Node::scroll(Scroll::vertical(idle_body(shell, compact)))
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
                        Node::avatar(Avatar::new(name, 30.0)),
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
