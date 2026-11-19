//! Shell menus on one glass surface: the power menu (Start and Quick
//! Settings), a taskbar app's menu, and the desktop menu. Step 9 replaces
//! these with the full context-menu model.

use crate::{
    LAYOUT_FLOATING, LAYOUT_TILING, Msg, Power, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell,
};
use crystal_renderer::Theme;
use crystal_ui::Fit;
use crystal_ui::geom::Insets;
use crystal_ui::icon::IconName;
use crystal_ui::layout::Column;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{menu, menu_item, menu_separator};

/// Menu width.
pub const WIDTH: f32 = 220.0;
const ROW: i32 = 32;
const SEPARATOR: i32 = 9;
const PADDING: i32 = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Power(Power),
    Launch(&'static str),
    NewWindow(String),
    CloseWindows(String),
    Layout(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Item {
        icon: IconName,
        label: String,
        action: Action,
    },
    Separator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    pub entries: Vec<Entry>,
    pub fit: Fit,
}

fn item(icon: IconName, label: &str, action: Action) -> Entry {
    Entry::Item {
        icon,
        label: label.into(),
        action,
    }
}

impl Menu {
    pub fn height(&self) -> i32 {
        self.entries
            .iter()
            .map(|entry| match entry {
                Entry::Item { .. } => ROW,
                Entry::Separator => SEPARATOR,
            })
            .sum::<i32>()
            + PADDING * 2
    }
}

/// Lock, Sleep, Restart, Shut down.
pub fn power(fit: Fit) -> Menu {
    Menu {
        entries: vec![
            item(IconName::Lock, "Lock", Action::Power(Power::Lock)),
            item(IconName::Moon, "Sleep", Action::Power(Power::Sleep)),
            item(
                IconName::RotateLeft,
                "Restart",
                Action::Power(Power::Restart),
            ),
            item(
                IconName::PowerOff,
                "Shut down",
                Action::Power(Power::ShutDown),
            ),
        ],
        fit,
    }
}

/// "New window" and "Close window(s)" for a taskbar app.
pub fn taskbar_app(key: &str, windows: usize, launchable: bool, fit: Fit) -> Menu {
    let mut entries = Vec::new();
    if launchable {
        entries.push(item(
            IconName::Plus,
            "New window",
            Action::NewWindow(key.into()),
        ));
    }
    if windows > 0 {
        entries.push(item(
            IconName::Xmark,
            if windows == 1 {
                "Close window"
            } else {
                "Close windows"
            },
            Action::CloseWindows(key.into()),
        ));
    }
    Menu { entries, fit }
}

/// The empty-desktop menu at output position `(x, y)`, kept 8px inside
/// the screen and clear of the taskbar.
pub fn desktop(shell: &Shell, x: i32, y: i32) -> Menu {
    let mut entries = vec![
        item(
            IconName::Terminal,
            "Open terminal",
            Action::Launch("crystal.onyx"),
        ),
        item(
            IconName::Folder,
            "Open files",
            Action::Launch("crystal.lattice"),
        ),
        Entry::Separator,
    ];
    if !shell.compact() {
        entries.push(if shell.layout == LAYOUT_TILING {
            item(
                IconName::Clone,
                "Switch to floating",
                Action::Layout(LAYOUT_FLOATING),
            )
        } else {
            item(
                IconName::TableColumns,
                "Switch to tiling",
                Action::Layout(LAYOUT_TILING),
            )
        });
    }
    entries.push(item(
        IconName::Image,
        "Change wallpaper",
        Action::Launch("crystal.refract"),
    ));
    entries.push(item(
        IconName::Gear,
        "Personalize",
        Action::Launch("crystal.refract"),
    ));
    let mut menu = Menu {
        entries,
        fit: Fit {
            x: 0,
            y: 0,
            from_bottom: false,
        },
    };
    let (width, height) = (shell.output.0 as i32, shell.output.1 as i32);
    let top = if shell.compact() {
        Theme::PHONE_STATUS_HEIGHT as i32 + 8
    } else {
        8
    };
    let bottom = height
        - if shell.compact() {
            Theme::PHONE_TASKBAR_RESERVE as i32
        } else {
            Theme::TASKBAR_RESERVE as i32
        };
    let x = x.clamp(8, (width - WIDTH as i32 - 8).max(8));
    let y = y.clamp(top, (bottom - menu.height()).max(top));
    menu.fit = Fit {
        x: x - SHADOW_SIDE,
        y: y - SHADOW_TOP,
        from_bottom: false,
    };
    menu
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let Some(current) = &shell.menu else {
        return Node::column(Column::new(Vec::new()));
    };
    let rows = current
        .entries
        .iter()
        .map(|entry| match entry {
            Entry::Item {
                icon,
                label,
                action,
            } => menu_item(Some(*icon), label, None, false, Msg::Menu(action.clone())),
            Entry::Separator => menu_separator(),
        })
        .collect();
    Node::column(
        Column::new(vec![menu(rows, WIDTH)]).with_padding(Insets::new(
            SHADOW_TOP as f32,
            SHADOW_SIDE as f32,
            SHADOW_BOTTOM as f32,
            SHADOW_SIDE as f32,
        )),
    )
}
