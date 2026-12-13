//! Item models for the shell's shared menus.

use crate::{Layout, Power, Shell, Window, protocol};
use crystal_ui::icon::{IconName, app_glyph};
use crystal_ui::widgets::{MenuAction, MenuItem, MenuSpec};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Power(Power),
    Launch(&'static str),
    Settings(&'static str),
    NewWindow(String),
    CloseWindows(String),
    /// Pins the taskbar key, or unpins it.
    TaskbarPin(String),
    /// Moves a pinned taskbar key to a slot among the shown pins.
    TaskbarMove(String, usize),
    Layout(Layout),
    Window {
        id: (u64, u32),
        request: u16,
        value: Option<u32>,
    },
    TrayMenuItem {
        bus_name: String,
        menu_path: String,
        id: i32,
    },
    Unavailable,
}

fn item(icon: IconName, label: &str, action: Action) -> MenuAction<Action> {
    MenuAction::new(label, Some(icon), action)
}

/// The power menu; `switch_user` adds Switch user when Crystal's login
/// manager runs.
pub fn power(switch_user: bool) -> MenuSpec<Action> {
    let mut items = vec![
        item(IconName::Lock, "Lock", Action::Power(Power::Lock)).into(),
        item(IconName::Moon, "Sleep", Action::Power(Power::Sleep)).into(),
        MenuItem::Separator,
    ];
    if switch_user {
        items.push(
            item(
                IconName::UserGroup,
                "Switch user",
                Action::Power(Power::SwitchUser),
            )
            .into(),
        );
    }
    MenuSpec::new(
        items
            .into_iter()
            .chain([
                item(
                    IconName::RightFromBracket,
                    "Log out",
                    Action::Power(Power::LogOut),
                )
                .into(),
                item(
                    IconName::RotateLeft,
                    "Restart",
                    Action::Power(Power::Restart),
                )
                .into(),
                item(
                    IconName::PowerOff,
                    "Shut down",
                    Action::Power(Power::ShutDown),
                )
                .destructive()
                .into(),
            ])
            .collect(),
    )
    .with_header("Power", IconName::PowerOff)
}

pub fn taskbar_app(shell: &Shell, key: &str) -> MenuSpec<Action> {
    let launchable = crate::taskbar::launchable(shell, key);
    let windows = shell.taskbar_windows(key).len();
    let mut entries = Vec::new();
    if launchable {
        entries.push(item(IconName::Plus, "New window", Action::NewWindow(key.into())).into());
    }
    let pinned = shell
        .config
        .current()
        .taskbar_pins
        .iter()
        .any(|pin| pin == key);
    if pinned || launchable {
        let label = if pinned {
            "Unpin from taskbar"
        } else {
            "Pin to taskbar"
        };
        entries.push(item(IconName::Star, label, Action::TaskbarPin(key.into())).into());
    }
    let pins = crate::taskbar::shown_pins(shell);
    if let Some(slot) = pins.iter().position(|pin| pin == key) {
        if slot > 0 {
            entries.push(
                item(
                    IconName::ChevronLeft,
                    "Move left",
                    Action::TaskbarMove(key.into(), slot - 1),
                )
                .into(),
            );
        }
        if slot + 1 < pins.len() {
            entries.push(
                item(
                    IconName::ChevronRight,
                    "Move right",
                    Action::TaskbarMove(key.into(), slot + 1),
                )
                .into(),
            );
        }
    }
    if windows > 0 {
        let label = if windows == 1 {
            "Close window"
        } else {
            "Close windows"
        };
        entries.push(
            item(IconName::Xmark, label, Action::CloseWindows(key.into()))
                .destructive()
                .into(),
        );
    }
    MenuSpec::new(entries).with_header(crate::taskbar::display_name(shell, key), app_glyph(key).0)
}

pub fn desktop(shell: &Shell) -> MenuSpec<Action> {
    let unavailable = |label, glyph| {
        MenuAction::new(label, glyph, Action::Unavailable)
            .disabled()
            .into()
    };
    let submenu = |label: &str, glyph, items| MenuItem::Submenu {
        label: label.into(),
        glyph: Some(glyph),
        items,
    };
    // Lattice owns desktop icons and file operations when its desktop layer arrives.
    let mut entries = vec![
        submenu(
            "View",
            IconName::TableCellsLarge,
            vec![
                unavailable("Large icons", None),
                unavailable("Medium icons", None),
                unavailable("Small icons", None),
                MenuItem::Separator,
                unavailable("Show desktop icons", None),
            ],
        ),
        submenu(
            "Sort by",
            IconName::ArrowDownAZ,
            vec![
                unavailable("Name", None),
                unavailable("Date modified", None),
            ],
        ),
        MenuItem::Separator,
        submenu(
            "New",
            IconName::Plus,
            vec![
                unavailable("Folder", Some(IconName::FolderPlus)),
                unavailable("Text file", Some(IconName::FileCirclePlus)),
            ],
        ),
        item(IconName::Paste, "Paste", Action::Unavailable)
            .with_shortcut("Ctrl+V")
            .disabled()
            .into(),
        MenuItem::Separator,
        item(
            IconName::Terminal,
            "Open terminal",
            Action::Launch("crystal.onyx"),
        )
        .with_shortcut("Super+Q")
        .into(),
        item(
            IconName::Folder,
            "Open files",
            Action::Launch("crystal.lattice"),
        )
        .with_shortcut("Super+E")
        .into(),
    ];
    if !shell.compact() {
        let layout = match shell.layout {
            Layout::Tiling => item(
                IconName::Clone,
                "Switch to floating",
                Action::Layout(Layout::Floating),
            ),
            Layout::Floating => item(
                IconName::TableColumns,
                "Switch to tiling",
                Action::Layout(Layout::Tiling),
            ),
        };
        entries.push(layout.with_shortcut("Super+⇧+Space").into());
    }
    entries.extend([
        MenuItem::Separator,
        item(
            IconName::Image,
            "Change wallpaper",
            Action::Settings("wallpaper"),
        )
        .into(),
        item(
            IconName::Display,
            "Display settings",
            Action::Settings("display"),
        )
        .into(),
        item(
            IconName::Gear,
            "Personalize",
            Action::Settings("appearance"),
        )
        .into(),
    ]);
    let mut spec = MenuSpec::new(entries).with_header("Desktop", IconName::Display);
    let now = (!shell.deterministic)
        .then(crystal_sys::time::local_time)
        .flatten();
    let config = shell.config.current();
    let subtitle = if let Some((_, rule)) = config.active_wallpaper_rule(now) {
        format!("{} wallpaper", rule.name)
    } else {
        let title = match config.wallpaper.as_str() {
            "aurora" => "Aurora",
            "midnight" => "Midnight",
            "dusk" => "Dusk",
            "ember" => "Ember",
            "snow" => "Snow",
            "nebula" => "Nebula",
            _ => "Custom",
        };
        format!("{title} wallpaper")
    };
    spec.subtitle = Some(subtitle);
    spec
}

pub fn window(shell: &Shell, window: &Window) -> MenuSpec<Action> {
    let id = window.id();
    let request = |request, value| Action::Window { id, request, value };
    let mut entries = Vec::new();
    if shell.layout == Layout::Tiling && !shell.compact() {
        let (label, icon) = if window.floating {
            ("Tile window", IconName::TableColumns)
        } else {
            ("Float window", IconName::Clone)
        };
        entries.push(
            item(
                icon,
                label,
                request(
                    protocol::SHELL_REQ_SET_FLOATING,
                    Some(u32::from(!window.floating)),
                ),
            )
            .into(),
        );
    }
    if (window.floating || shell.layout == Layout::Floating) && !shell.compact() {
        let (label, icon) = if window.maximized {
            ("Restore", IconName::WindowRestore)
        } else {
            ("Maximize", IconName::Maximize)
        };
        entries.push(
            item(
                icon,
                label,
                request(
                    protocol::SHELL_REQ_SET_MAXIMIZED,
                    Some(u32::from(!window.maximized)),
                ),
            )
            .into(),
        );
    }
    let fullscreen = if window.fullscreen {
        "Leave fullscreen"
    } else {
        "Fullscreen"
    };
    entries.push(
        item(
            IconName::Expand,
            fullscreen,
            request(
                protocol::SHELL_REQ_SET_FULLSCREEN,
                Some(u32::from(!window.fullscreen)),
            ),
        )
        .with_shortcut("Super+F")
        .into(),
    );
    if !shell.compact() {
        let flags = shell.window_flags.get(&id).copied().unwrap_or(0);
        let always_on_top = (flags & 1) != 0;
        let pip = (flags & 2) != 0;
        entries.push(
            item(
                IconName::LayerGroup,
                if always_on_top {
                    "Unpin from top"
                } else {
                    "Always on top"
                },
                request(
                    protocol::SHELL_REQ_SET_ALWAYS_ON_TOP,
                    Some(u32::from(!always_on_top)),
                ),
            )
            .with_shortcut("Super+P")
            .into(),
        );
        entries.push(
            item(
                IconName::Display,
                if pip {
                    "Leave Picture-in-Picture"
                } else {
                    "Picture-in-Picture"
                },
                request(protocol::SHELL_REQ_SET_PIP, Some(u32::from(!pip))),
            )
            .with_shortcut("Super+⇧+P")
            .into(),
        );
        entries.push(MenuItem::Submenu {
            label: "Snap".into(),
            glyph: Some(IconName::TableCellsLarge),
            items: vec![
                MenuAction::new(
                    "Left half",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(0)),
                )
                .into(),
                MenuAction::new(
                    "Right half",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(1)),
                )
                .into(),
                MenuItem::Separator,
                MenuAction::new(
                    "Top-left quarter",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(3)),
                )
                .with_shortcut("Super+Ctrl+1")
                .into(),
                MenuAction::new(
                    "Top-right quarter",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(4)),
                )
                .with_shortcut("Super+Ctrl+2")
                .into(),
                MenuAction::new(
                    "Bottom-left quarter",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(5)),
                )
                .with_shortcut("Super+Ctrl+3")
                .into(),
                MenuAction::new(
                    "Bottom-right quarter",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(6)),
                )
                .with_shortcut("Super+Ctrl+4")
                .into(),
                MenuItem::Separator,
                MenuAction::new(
                    "60% left",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(7)),
                )
                .into(),
                MenuAction::new(
                    "40% right",
                    None,
                    request(protocol::SHELL_REQ_SNAP_WINDOW, Some(8)),
                )
                .into(),
            ],
        });
    }
    entries.push(MenuItem::Separator);
    for workspace in 0..crate::taskbar::workspace_count(shell) {
        if workspace == window.workspace {
            continue;
        }
        let number = workspace + 1;
        entries.push(
            MenuAction::new(
                format!("Move to workspace {number}"),
                None,
                request(protocol::SHELL_REQ_MOVE_TO_WORKSPACE, Some(workspace)),
            )
            .with_shortcut(format!("Super+⇧+{number}"))
            .into(),
        );
    }
    entries.push(MenuItem::Separator);
    entries.push(
        item(
            IconName::Xmark,
            "Close",
            request(protocol::SHELL_REQ_CLOSE, None),
        )
        .with_shortcut("Super+C")
        .destructive()
        .into(),
    );
    MenuSpec::new(entries).with_header(&window.title, app_glyph(&window.app_id).0)
}
