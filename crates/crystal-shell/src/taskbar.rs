//! The taskbar (`plan/design.md`, "Taskbar"): floating glass 8px
//! from the bottom and sides, 48px high, 16px radius. Three columns, with
//! the left and right ones equally wide so the centre group stays centred:
//! workspaces and the layout button; Start and the apps; status and clock.

use crate::{
    Layout, Msg, PHONE_TASKBAR_SURFACE_HEIGHT, Panel, Shell, TASKBAR_SURFACE_HEIGHT, Toggle,
};
use crystal_renderer::Theme;
use crystal_ui::geom::{Insets, Point, Radii};
use crystal_ui::icon::{IconName, app_glyph};
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row, Stack};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    AppIcon, Badge, Diagram, DiagramKind, Divider, Icon, Label, Logo, status_strip,
    status_strip_button, taskbar_app, taskbar_app_scaled, taskbar_button, workspace_pill,
};

/// Workspaces always shown; higher ones appear while occupied or active.
const MIN_WORKSPACES: u32 = 5;
const CELL: f32 = 44.0;
const BUTTON: f32 = 40.0;
const GAP: f32 = 2.0;
const PADDING: f32 = 6.0;
/// One app cell and the gap after it.
const STEP: f32 = CELL + GAP;
/// Travel before a press on a pin becomes a reorder drag instead of a click.
const DRAG_SLOP: f32 = 8.0;
/// `crystal_shell_v1.window_flags` bit: the window wants attention.
const WINDOW_ATTENTION: u32 = 1 << 2;
/// Maximum icon scale boost on the hovered desktop taskbar app (1.20×).
pub const HOVER_SCALE_BOOST: f32 = 0.20;
/// Subtle centered scale boost on the hovered Start logo (1.08×, no lift).
pub const START_HOVER_SCALE_BOOST: f32 = 0.08;
/// Maximum upward icon lift in logical pixels on the hovered desktop taskbar app.
pub const HOVER_LIFT_PX: f32 = 3.5;
/// Slot radius over which neighbour magnification falls off to zero.
const HOVER_RADIUS: f32 = 2.4;
/// Synthetic hover key for the Start button (exempt from the app wave).
pub const START_HOVER_KEY: &str = "\0start";

/// Subtle raised-cosine-squared falloff in `0.0..=1.0` for an item `distance`
/// slots away from the hovered taskbar app.
#[must_use]
pub fn hover_falloff(distance: f32) -> f32 {
    let d = distance.abs();
    if d >= HOVER_RADIUS {
        return 0.0;
    }
    let c = 0.5 * (1.0 + (std::f32::consts::PI * d / HOVER_RADIUS).cos());
    c * c
}

/// Target magnification factor (`0.0..=1.0`) for Start (in-place micro-scale
/// only) and each taskbar app (neighbour wave).
pub fn hover_targets(shell: &Shell) -> Vec<(String, f32)> {
    let items = items(shell);
    let dragging = shell.taskbar_drag.as_ref().is_some_and(Drag::moved);
    let hovered = if shell.compact() || dragging {
        None
    } else {
        shell.taskbar_hover.as_deref()
    };

    let mut targets = Vec::with_capacity(items.len() + 1);
    // Start is exempt from the app neighbour wave: it only subtly expands in
    // place when directly hovered.
    let start_target = if hovered == Some(START_HOVER_KEY) {
        1.0
    } else {
        0.0
    };
    targets.push((START_HOVER_KEY.to_owned(), start_target));

    let hovered_app_slot = hovered.and_then(|key| items.iter().position(|item| item.key == key));
    for (slot, item) in items.into_iter().enumerate() {
        let factor =
            hovered_app_slot.map_or(0.0, |hovered| hover_falloff(slot as f32 - hovered as f32));
        targets.push((item.key, factor));
    }
    targets
}

/// Current `(scale, lift_px)` for taskbar item `key` at `now`.
///
/// Start never lifts (`lift_px == 0.0`) and only scales subtly in place.
#[must_use]
pub fn item_magnify(shell: &Shell, key: &str, now: std::time::Instant) -> (f32, f32) {
    let factor = shell
        .taskbar_magnify
        .get(key)
        .map_or(0.0, |tween| tween.value(now))
        .clamp(0.0, 1.0);
    if key == START_HOVER_KEY {
        (1.0 + factor * START_HOVER_SCALE_BOOST, 0.0)
    } else {
        (1.0 + factor * HOVER_SCALE_BOOST, factor * HOVER_LIFT_PX)
    }
}

/// One app in the centre group: the pins from `config.json`
/// (`taskbar_pins`) first, then running apps that are not pinned.
pub struct Item {
    /// The app's id, a pinned program's absolute path, or the lower-cased
    /// window app id.
    pub key: String,
    /// The app's logo, or its glyph when it has none.
    pub icon: AppIcon,
}

/// A press on a pinned app, and the reorder drag it may become. While the
/// drag runs, [`items`] shows the app at `slot`; the release saves it there.
#[derive(Debug)]
pub struct Drag {
    key: String,
    /// The app's slot among the shown pins when pressed.
    from: usize,
    /// The slot it shows at now.
    slot: usize,
    /// Shown pins: the last slot is `pins - 1`.
    pins: usize,
    /// The press, in surface coordinates.
    origin: Option<f32>,
    /// How far the pointer has travelled from the press.
    travel: f32,
    moved: bool,
}

impl Drag {
    /// A press on `key`, or `None` when it is not a shown pin.
    pub fn start(shell: &Shell, key: String) -> Option<Self> {
        let pins = shown_pins(shell);
        let from = pins.iter().position(|pin| *pin == key)?;
        Some(Self {
            key,
            from,
            slot: from,
            pins: pins.len(),
            origin: None,
            travel: 0.0,
            moved: false,
        })
    }

    /// The press, at surface x `x`.
    pub fn press(&mut self, x: f32) {
        self.origin = Some(x);
    }

    /// A motion to surface x `x`. Whether its slot changed.
    pub fn motion(&mut self, x: f32) -> bool {
        let Some(origin) = self.origin else {
            return false;
        };
        let travel = x - origin;
        if !self.moved && travel.abs() <= DRAG_SLOP {
            return false;
        }
        self.moved = true;
        self.travel = travel;
        let slot = (self.from as f32 + travel / STEP)
            .round()
            .clamp(0.0, self.pins.saturating_sub(1) as f32) as usize;
        let changed = slot != self.slot;
        self.slot = slot;
        changed
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn slot(&self) -> usize {
        self.slot
    }

    /// Whether the press travelled far enough to be a drag, not a click.
    pub fn moved(&self) -> bool {
        self.moved
    }

    /// Where the dragged app is drawn: under the pointer, within the pins.
    fn drawn_x(&self) -> f32 {
        (slot_x(self.from) + self.travel).clamp(slot_x(0), slot_x(self.pins.saturating_sub(1)))
    }
}

/// Left edge of app `slot` in the centre group (after Start).
pub fn slot_x(slot: usize) -> f32 {
    BUTTON + GAP + slot as f32 * STEP
}

/// Where each of `items` is drawn now: the dragged app under the pointer,
/// sliding apps on their way, the rest in their slots.
pub fn drawn_positions(shell: &Shell, items: &[Item], now: std::time::Instant) -> Vec<f32> {
    let drag = shell.taskbar_drag.as_ref().filter(|drag| drag.moved);
    items
        .iter()
        .enumerate()
        .map(|(slot, item)| match drag {
            Some(drag) if drag.key == item.key => drag.drawn_x(),
            _ => shell
                .taskbar_slides
                .get(&item.key)
                .map_or(slot_x(slot), |slide| slide.value(now)),
        })
        .collect()
}

/// The pins the taskbar shows, in order (pins whose app is gone are hidden).
pub fn shown_pins(shell: &Shell) -> Vec<String> {
    shell
        .config
        .current()
        .taskbar_pins
        .iter()
        .filter(|pin| launchable(shell, pin))
        .cloned()
        .collect()
}

/// `pins` with `key` moved to `slot` among the shown pins; hidden pins keep
/// their places. `None` when `key` is not shown or would not move.
pub fn move_pin(shell: &Shell, pins: &[String], key: &str, slot: usize) -> Option<Vec<String>> {
    let shown: Vec<&String> = pins.iter().filter(|pin| launchable(shell, pin)).collect();
    let from = shown.iter().position(|pin| *pin == key)?;
    let slot = slot.min(shown.len() - 1);
    if from == slot {
        return None;
    }
    let mut order = shown;
    let moved = order.remove(from);
    order.insert(slot, moved);
    let mut result: Vec<String> = pins.iter().filter(|pin| *pin != key).cloned().collect();
    let at = match order.get(slot + 1) {
        // Before the shown pin that now follows it.
        Some(next) => result.iter().position(|pin| pin == *next)?,
        // Last: just after the shown pin that now precedes it.
        None => result.iter().position(|pin| pin == order[slot - 1])? + 1,
    };
    result.insert(at, key.to_owned());
    Some(result)
}

/// The icon for taskbar `key`: its logo when one was loaded, else its glyph.
pub fn app_icon(shell: &Shell, key: &str) -> AppIcon {
    match shell.logos.get(key) {
        Some(Some(logo)) => AppIcon::Logo(logo.clone()),
        _ => {
            let (glyph, color) = app_glyph(key);
            AppIcon::Glyph(glyph, color)
        }
    }
}

/// Whether taskbar `key` is a program file (started through
/// `crystal_ui::runner`) rather than an installed app.
pub fn is_program(key: &str) -> bool {
    key.starts_with('/')
}

/// Flatpak application ID when `key` uses the `flatpak:<app-id>` form.
pub fn flatpak_id(key: &str) -> Option<&str> {
    key.strip_prefix("flatpak:").filter(|id| !id.is_empty())
}

/// Most `$PATH` lookups remembered between minute boundaries.
const PATH_CACHE_LIMIT: usize = 64;

thread_local! {
    /// `$PATH` lookups for pinned commands: the taskbar view asks on every
    /// rebuild, and each miss would stat every `$PATH` directory.
    static PATH_LOOKUPS: std::cell::RefCell<std::collections::HashMap<String, bool>> =
        std::cell::RefCell::default();
}

/// Forgets cached `$PATH` lookups (on the minute), so
/// a command installed or removed since shows up within a minute.
pub fn forget_path_lookups() {
    PATH_LOOKUPS.with(|cache| cache.borrow_mut().clear());
}

/// Whether `name` resolves to an executable file on `$PATH`.
pub fn command_in_path(name: &str) -> bool {
    if name.is_empty() || name.contains('/') {
        return false;
    }
    if let Some(found) = PATH_LOOKUPS.with(|cache| cache.borrow().get(name).copied()) {
        return found;
    }
    let found = std::env::var_os("PATH").is_some_and(|path_var| {
        std::env::split_paths(&path_var).any(|dir| {
            let candidate = dir.join(name);
            crystal_sys::fs::metadata(&candidate)
                .is_ok_and(|meta| meta.is_file() && crystal_sys::fs::is_executable(&meta))
        })
    });
    PATH_LOOKUPS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= PATH_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(name.to_owned(), found);
    });
    found
}

/// Whether `key` can start from the taskbar, and so can be pinned.
pub fn launchable(shell: &Shell, key: &str) -> bool {
    if is_program(key) {
        crystal_sys::fs::metadata(key).is_ok_and(|metadata| metadata.is_file())
    } else if flatpak_id(key).is_some() {
        true
    } else {
        shell.apps.iter().any(|app| app.id == key) || command_in_path(key)
    }
}

/// The name shown for `key`: the app's name, Flatpak ID, or the program's file name.
pub fn display_name<'a>(shell: &'a Shell, key: &'a str) -> &'a str {
    if is_program(key) {
        return std::path::Path::new(key)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(key);
    }
    if let Some(id) = flatpak_id(key) {
        return shell
            .apps
            .iter()
            .find(|app| app.id.eq_ignore_ascii_case(id))
            .map_or(id, |app| &app.name);
    }
    shell
        .apps
        .iter()
        .find(|app| app.id == key)
        .map_or(key, |app| &app.name)
}

/// The taskbar key of a window: its app's id, a matching `flatpak:<id>` or
/// pinned program whose file name starts with the window's app id ("obsidian"
/// for `Obsidian-1.5.AppImage`), or the lower-cased app id.
pub fn window_key(shell: &Shell, app_id: &str) -> String {
    if let Some(app) = crate::apps::app_for_window(&shell.apps, app_id) {
        return app.id.clone();
    }
    let id = app_id.to_lowercase();
    let short = id.rsplit('.').next().unwrap_or(&id);
    shell
        .config
        .current()
        .taskbar_pins
        .iter()
        .find(|pin| {
            if let Some(fp) = flatpak_id(pin) {
                return fp.eq_ignore_ascii_case(app_id)
                    || fp
                        .rsplit('.')
                        .next()
                        .is_some_and(|s| s.eq_ignore_ascii_case(short));
            }
            is_program(pin)
                && !short.is_empty()
                && std::path::Path::new(pin.as_str())
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|stem| {
                        let stem = stem.to_lowercase();
                        stem == short || stem.split(['-', '_', ' ', '.']).next() == Some(short)
                    })
        })
        .cloned()
        .unwrap_or(id)
}

/// Whether `path` points to a generic script/runtime interpreter rather than a
/// standalone application binary.
fn is_generic_interpreter(path: &str) -> bool {
    let Some(name) = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
    else {
        return true;
    };
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "fish"
            | "python"
            | "python3"
            | "perl"
            | "ruby"
            | "node"
            | "nodejs"
            | "java"
            | "javaw"
            | "electron"
            | "wine"
            | "wine64"
            | "wine-preloader"
            | "wine64-preloader"
            | "flatpak"
            | "bwrap"
            | "xdg-dbus-proxy"
    ) || lower.starts_with("python3.")
}

/// The taskbar key for a live `window`, resolving AppImages (`APPIMAGE`),
/// installed desktop entries, Flatpaks (`FLATPAK_ID`), matching pins, and
/// standalone executables so non-desktop apps can be pinned from the taskbar.
pub fn window_key_for(shell: &Shell, window: &crate::Window) -> String {
    let origin = shell.process_origins.get(&window.pid);
    if let Some(appimage) = origin.and_then(|o| o.appimage.as_deref()) {
        return appimage.to_owned();
    }
    if let Some(app) = crate::apps::app_for_window(&shell.apps, &window.app_id) {
        return app.id.clone();
    }
    if let Some(fp_id) = origin.and_then(|o| o.flatpak_id.as_deref()) {
        return format!("flatpak:{fp_id}");
    }
    let key = window_key(shell, &window.app_id);
    if !launchable(shell, &key)
        && let Some(exe) = origin.and_then(|o| o.executable.as_deref())
        && !is_generic_interpreter(exe)
    {
        return exe.to_owned();
    }
    key
}

pub fn items(shell: &Shell) -> Vec<Item> {
    let mut items: Vec<Item> = shell
        .config
        .current()
        .taskbar_pins
        .iter()
        .filter(|pin| launchable(shell, pin))
        .map(|pin| {
            let mut icon = app_icon(shell, pin);
            if matches!(icon, AppIcon::Glyph(..))
                && let Some(logo) = shell
                    .windows
                    .iter()
                    .find(|window| window_key_for(shell, window) == *pin)
                    .and_then(|window| shell.window_icons.get(&window.id()))
            {
                icon = AppIcon::Logo(logo.clone());
            }
            Item {
                key: pin.clone(),
                icon,
            }
        })
        .collect();
    if let Some(drag) = shell.taskbar_drag.as_ref().filter(|drag| drag.moved)
        && let Some(from) = items.iter().position(|item| item.key == drag.key)
    {
        let item = items.remove(from);
        items.insert(drag.slot.min(items.len()), item);
    }
    for window in &shell.windows {
        let key = window_key_for(shell, window);
        if !items.iter().any(|item| item.key == key) {
            let mut icon = app_icon(shell, &key);
            // An app without a logo shows the icon its window set.
            if matches!(icon, AppIcon::Glyph(..))
                && let Some(logo) = shell.window_icons.get(&window.id())
            {
                icon = AppIcon::Logo(logo.clone());
            }
            items.push(Item { key, icon });
        }
    }
    items
}

/// The apps with a window on `workspace`, in the order they opened: what
/// another display's taskbar shows (pins stay on the main display's).
pub fn screen_items(shell: &Shell, workspace: u32) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    for window in shell.windows.iter().filter(|w| w.workspace == workspace) {
        let key = window_key_for(shell, window);
        if items.iter().any(|item| item.key == key) {
            continue;
        }
        let mut icon = app_icon(shell, &key);
        if matches!(icon, AppIcon::Glyph(..))
            && let Some(logo) = shell.window_icons.get(&window.id())
        {
            icon = AppIcon::Logo(logo.clone());
        }
        items.push(Item { key, icon });
    }
    items
}

/// What one display's taskbar shows: its width and the workspace the
/// display shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub width: u32,
    pub workspace: u32,
    /// The main display's taskbar, the only one with pins, workspaces,
    /// and status.
    pub primary: bool,
}

impl Bar {
    /// Display `index`'s taskbar (the primary's is index 0).
    pub fn for_screen(shell: &Shell, index: usize) -> Self {
        match shell.screens.get(index) {
            Some(screen) if index > 0 => Self {
                width: screen.width,
                workspace: screen.workspace,
                primary: false,
            },
            Some(screen) => Self {
                width: shell.output.0,
                workspace: screen.workspace,
                primary: true,
            },
            None => Self {
                width: shell.output.0,
                workspace: shell.workspace,
                primary: true,
            },
        }
    }
}

/// Workspaces the switcher shows (1–5, plus occupied or active higher ones).
pub fn workspace_count(shell: &Shell) -> u32 {
    workspace_count_for(shell, shell.workspace)
}

/// Like [`workspace_count`] for a display showing `workspace`.
fn workspace_count_for(shell: &Shell, workspace: u32) -> u32 {
    let highest_occupied = (0..9)
        .rev()
        .find(|index| shell.occupancy & (1 << index) != 0)
        .map_or(0, |index| index + 1);
    MIN_WORKSPACES
        .max(workspace + 1)
        .max(highest_occupied)
        .min(9)
}

fn centre_width(count: usize) -> f32 {
    BUTTON + count as f32 * (CELL + GAP)
}

/// Width of each side column.
fn side_width(width: u32, count: usize) -> f32 {
    let inner = width as f32 - Theme::TASKBAR_MARGIN as f32 * 2.0 - PADDING * 2.0;
    ((inner - centre_width(count)) * 0.5).max(0.0)
}

fn small_icon(name: IconName, color: ColorToken, dimmed: bool) -> Node<Msg> {
    Node::icon(
        Icon::new(name)
            .with_size(14.0)
            .with_box_size(16.0)
            .with_color(color)
            .dimmed(dimmed),
    )
}

/// Icon and semantic color for a battery state (green bolt when charging,
/// amber leaf when power saver is on, warning at <= 30%, error at <= 15%).
pub fn battery_icon_for(
    battery: crystal_sys::power::Battery,
    power_saver: bool,
) -> (IconName, ColorToken) {
    if battery.charging {
        (IconName::Bolt, ColorToken::Ok)
    } else if battery.percent <= 15 {
        let icon = if power_saver {
            IconName::Leaf
        } else {
            IconName::battery(battery.percent)
        };
        (icon, ColorToken::Error)
    } else if power_saver {
        (IconName::Leaf, ColorToken::Warn)
    } else if battery.percent <= 30 {
        (IconName::battery(battery.percent), ColorToken::Warn)
    } else {
        (IconName::battery(battery.percent), ColorToken::Text)
    }
}

/// Battery icon with the percentage rendered inside the cell, plus state
/// indicators for charging (green bolt), power saver (amber leaf), and low
/// battery (amber/red tint).
fn battery_indicator(battery: crystal_sys::power::Battery, power_saver: bool) -> Node<Msg> {
    let (_, tone) = battery_icon_for(battery, power_saver);
    let mut inside = Vec::new();
    if battery.charging {
        inside.push(Node::icon(
            Icon::new(IconName::Bolt)
                .with_size(9.0)
                .with_box_size(9.0)
                .with_color(ColorToken::Ok),
        ));
    }
    if power_saver {
        let leaf_color = if !battery.charging && battery.percent <= 15 {
            ColorToken::Error
        } else {
            ColorToken::Warn
        };
        inside.push(Node::icon(
            Icon::new(IconName::Leaf)
                .with_size(9.0)
                .with_box_size(9.0)
                .with_color(leaf_color),
        ));
    }
    inside.push(Node::label(
        Label::new(battery.percent.to_string())
            .with_style(TextStyle::micro().with_tabular(true).with_line_height(1.0))
            .with_color(tone),
    ));
    let body_width = match (battery.charging, power_saver) {
        (true, true) => 44.0,
        (true, false) | (false, true) => 34.0,
        (false, false) => 26.0,
    };
    let body = Node::panel_box(
        PanelBox::new(
            Row::new(inside)
                .with_gap(1.0)
                .with_align(Align::Center)
                .with_justify(Justify::Center)
                .node(),
        )
        .with_border(tone)
        .with_radii(Radii::uniform(4.0)),
    )
    .width_px(body_width)
    .height_px(16.0);
    let nub = Node::panel_box(
        PanelBox::new(Node::row(Vec::new()))
            .with_background(tone)
            .with_radii(Radii::new(0.0, 1.5, 1.5, 0.0)),
    )
    .width_px(2.0)
    .height_px(7.0);
    Row::new(vec![body, nub])
        .with_gap(1.0)
        .with_align(Align::Center)
        .node()
}

/// `a11y_reading` bit for the screen reader and the agent.
pub const READING_SCREEN_READER: u32 = 1;
pub const READING_AGENT: u32 = 2;

/// I8: which consumers read windows right now, from the compositor's
/// `a11y_reading` event only (no app can draw or hide it). The screen
/// reader shows the accessibility figure, the agent a robot, both in
/// `accent`. The screen reader's figure only informs; the robot is a button
/// that ends every AI connection session.
pub fn reading_indicator(shell: &Shell) -> Option<Node<Msg>> {
    let kinds = shell.a11y_reading;
    let mut items = Vec::new();
    if kinds & READING_SCREEN_READER != 0 {
        items.push(reading_figure());
    }
    if kinds & READING_AGENT != 0 {
        items.push(
            taskbar_button(
                small_icon(IconName::Robot, ColorToken::Accent, false),
                10.0,
                true,
            )
            .on_click(Msg::EndAgentSessions)
            .semantics(
                crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button)
                    .with_label("AI connection is reading windows. End the session")
                    .with_live(true),
            ),
        );
    }
    if items.is_empty() {
        return None;
    }
    Some(
        Row::new(items)
            .with_gap(2.0)
            .with_align(Align::Center)
            .node(),
    )
}

/// The screen reader's half of the reading indicator.
fn reading_figure() -> Node<Msg> {
    let icons = vec![small_icon(
        IconName::UniversalAccess,
        ColorToken::Accent,
        false,
    )];
    Node::panel_box(
        PanelBox::new(
            Row::new(icons)
                .with_gap(6.0)
                .with_align(Align::Center)
                .node(),
        )
        .with_padding(Insets::xy(8.0, 0.0)),
    )
    .height_px(40.0)
    .semantics(
        crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Label)
            .with_label("Screen reader is reading windows")
            .with_live(true),
    )
}

/// One-click system tray toggle that blocks idle screen-blanking and sleep.
fn block_sleep_button(shell: &Shell) -> Node<Msg> {
    let blocked = shell.quick().block_sleep;
    let color = if blocked {
        ColorToken::Accent
    } else {
        ColorToken::Text2
    };
    taskbar_button(small_icon(IconName::Eye, color, !blocked), 10.0, blocked)
        .on_click(Msg::Toggle(Toggle::BlockSleep))
        .semantics(
            crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Toggle)
                .with_label("Block sleep")
                .with_checked(blocked),
        )
}

/// One third-party StatusNotifierItem icon in the system tray.
fn tray_item_button(item: &crate::tray::TrayItem) -> Node<Msg> {
    let icon = match &item.logo {
        Some(logo) => AppIcon::Logo(logo.clone()),
        None => {
            let key = if !item.id.is_empty() {
                item.id.as_str()
            } else {
                item.display_title()
            };
            let (glyph, color) = app_glyph(key);
            AppIcon::Glyph(glyph, color)
        }
    };
    taskbar_button(icon.view(15.0, 18.0, 20.0), 0.0, false)
        .width_px(32.0)
        .on_click(Msg::TrayActivate(item.key.clone()))
        .on_middle(Msg::TraySecondary(item.key.clone()))
        .on_secondary(Msg::TrayMenu(item.key.clone()))
        .semantics(
            crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button)
                .with_label(item.display_title()),
        )
}

fn status_button(shell: &Shell) -> Node<Msg> {
    let quick = shell.quick();
    let mut icons = Vec::new();
    if quick.do_not_disturb {
        icons.push(small_icon(IconName::Moon, ColorToken::Text2, false));
    }
    icons.push(small_icon(
        IconName::Wifi,
        ColorToken::Text,
        !shell.wifi_on() || shell.status.network.is_none(),
    ));
    if shell.vpn_on() {
        icons.push(small_icon(IconName::ShieldHalved, ColorToken::Text, false));
    }
    let volume = if shell.status.muted() || shell.volume() == 0 {
        IconName::VolumeXmark
    } else {
        IconName::VolumeHigh
    };
    icons.push(small_icon(volume, ColorToken::Text, false));
    if let Some(battery) = shell.status.battery {
        icons.push(battery_indicator(battery, quick.power_saver));
    }
    taskbar_button(
        Row::new(icons)
            .with_gap(8.0)
            .with_align(Align::Center)
            .node(),
        10.0,
        shell.panel() == Some(Panel::Quick),
    )
    .on_click(Msg::StatusButton)
    .semantics(
        crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button)
            .with_label("Quick Settings"),
    )
}

/// The usage applet: CPU over memory in use (stacked like the clock and date),
/// opening the usage panel.
fn usage_button(shell: &Shell) -> Node<Msg> {
    let cpu_row = Row::new(vec![
        Node::icon(
            Icon::new(IconName::Microchip)
                .with_size(11.0)
                .with_box_size(13.0)
                .with_color(ColorToken::Text),
        ),
        Node::label(
            Label::new(shell.usage.cpu_text()).with_style(
                TextStyle::small()
                    .with_weight(FontWeight::Medium)
                    .with_tabular(true)
                    .with_line_height(1.2),
            ),
        ),
    ])
    .with_gap(5.0)
    .with_align(Align::Center)
    .node();
    let mem_row = Row::new(vec![
        Node::icon(
            Icon::new(IconName::Memory)
                .with_size(10.0)
                .with_box_size(13.0)
                .with_color(ColorToken::Text2),
        ),
        Node::label(
            Label::new(shell.usage.memory_text())
                .with_style(
                    TextStyle::caption()
                        .with_tabular(true)
                        .with_line_height(1.2),
                )
                .secondary(),
        ),
    ])
    .with_gap(5.0)
    .with_align(Align::Center)
    .node();
    taskbar_button(
        Column::new(vec![cpu_row, mem_row])
            .with_align(Align::Start)
            .with_justify(Justify::Center)
            .node(),
        10.0,
        shell.panel() == Some(Panel::Usage),
    )
    .on_click(Msg::UsageButton)
}

fn clock_button(shell: &Shell) -> Node<Msg> {
    let mut children = Vec::new();
    if shell.unread() > 0 {
        children.push(Node::badge(Badge::new(shell.unread())));
    }
    let mut lines = vec![Node::label(
        Label::new(&shell.status.clock).with_style(
            TextStyle::small()
                .with_weight(FontWeight::Medium)
                .with_tabular(true)
                .with_line_height(1.2),
        ),
    )];
    lines.push(Node::label(
        Label::new(&shell.status.date)
            .with_style(TextStyle::caption().with_line_height(1.2))
            .secondary(),
    ));
    children.push(Column::new(lines).with_align(Align::End).node());
    taskbar_button(
        Row::new(children)
            .with_gap(8.0)
            .with_align(Align::Center)
            .node(),
        10.0,
        shell.panel() == Some(Panel::Centre),
    )
    .on_click(Msg::ClockButton)
}

/// What a screen reader says for an icon-only taskbar app button: the
/// app's name, and "running" when it has windows.
fn app_semantics(name: &str, running: bool) -> crystal_ui::a11y::Semantics {
    let semantics =
        crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button).with_label(name);
    if running {
        semantics.with_description("running")
    } else {
        semantics
    }
}

#[cfg(test)]
pub fn view(shell: &Shell) -> Node<Msg> {
    view_on(shell, Bar::for_screen(shell, 0))
}

/// One display's taskbar.
pub fn view_on(shell: &Shell, bar: Bar) -> Node<Msg> {
    if bar.width == 0 {
        return Node::column(Vec::new());
    }
    let compact = shell.compact();
    let items = if bar.primary || compact {
        items(shell)
    } else {
        screen_items(shell, bar.workspace)
    };
    let now = std::time::Instant::now();

    // Centre: Start and the apps.
    let focused_key = shell
        .windows
        .iter()
        .find(|window| {
            window.id() == shell.focus
                && !window.minimized
                && (compact || window.workspace == bar.workspace)
        })
        .map(|window| window_key_for(shell, window));
    let start_scale = if compact {
        1.0
    } else {
        item_magnify(shell, START_HOVER_KEY, now).0
    };
    let mut start = taskbar_button(
        Node::logo(Logo::new(22.0 * start_scale)),
        0.0,
        shell.panel() == Some(Panel::Start),
    )
    .width_px(BUTTON)
    .on_click(Msg::StartButton)
    .semantics(
        crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button).with_label("Start"),
    );
    if !compact {
        start = start.on_hover(
            Msg::TaskbarHover(START_HOVER_KEY.into()),
            Msg::TaskbarUnhover(START_HOVER_KEY.into()),
        );
    }
    let mut centre = Vec::with_capacity(items.len() + 1);
    let pinned = &shell.config.current().taskbar_pins;
    for item in &items {
        let windows = shell.taskbar_windows(&item.key);
        let running = !windows.is_empty();
        let focused = focused_key.as_deref() == Some(item.key.as_str());
        let attention = windows.iter().any(|window| {
            shell.window_flags.get(&window.id()).copied().unwrap_or(0) & WINDOW_ATTENTION != 0
        });
        let mut button = if compact {
            taskbar_app(&item.icon, running, focused, attention)
        } else {
            let (scale, lift) = item_magnify(shell, &item.key, now);
            taskbar_app_scaled(&item.icon, running, focused, attention, scale, lift)
        }
        .on_click(Msg::TaskbarApp(item.key.clone()))
        .on_middle(Msg::TaskbarNew(item.key.clone()))
        .on_secondary(Msg::TaskbarMenu(item.key.clone()))
        .semantics(app_semantics(display_name(shell, &item.key), running));
        if compact {
            button = button.on_long_press(Msg::TaskbarMenu(item.key.clone()));
        } else {
            button = button.on_hover(
                Msg::TaskbarHover(item.key.clone()),
                Msg::TaskbarUnhover(item.key.clone()),
            );
            if bar.primary && pinned.contains(&item.key) {
                // Dragging a pin along the taskbar reorders it. The key keeps the
                // dragged node alive while it moves between slots.
                button = button
                    .key(format!("taskbar-app:{}", item.key))
                    .on_press(Msg::TaskbarPress(item.key.clone()))
                    .on_pointer_down(Msg::TaskbarPointerDown)
                    .on_pointer_drag(Msg::TaskbarDragMove)
                    .on_pointer_up(Msg::TaskbarDragEnd);
            }
        }
        centre.push(button);
    }

    if compact {
        centre.insert(0, start);
        let dock_row = Row::new(centre)
            .with_gap(GAP)
            .with_align(Align::Center)
            .with_justify(Justify::Center)
            .node()
            .fill_width();
        let bar = Node::panel_box(
            PanelBox::new(dock_row)
                .with_radii(Radii::uniform(Theme::PHONE_TASKBAR_RADIUS as f32))
                .with_padding(Insets::xy(PADDING, 0.0))
                .with_glass(WidgetGlass::Glass { floating: true }),
        )
        .height_px(Theme::PHONE_TASKBAR_HEIGHT as f32)
        .fill_width();
        let margin = Theme::TASKBAR_MARGIN as f32;
        let top = PHONE_TASKBAR_SURFACE_HEIGHT as f32 - Theme::PHONE_TASKBAR_HEIGHT as f32 - margin;
        return Column::new(vec![bar])
            .with_padding(Insets::new(top, margin, margin, margin))
            .node();
    }

    let side = side_width(bar.width, items.len());
    if !bar.primary {
        return extra_bar(start, centre, side);
    }

    // Left: workspaces, divider, layout button.
    let pills = (0..workspace_count_for(shell, bar.workspace))
        .map(|index| {
            workspace_pill(
                index + 1,
                index == bar.workspace,
                shell.occupancy & (1 << index) != 0,
                Msg::Workspace(index),
            )
        })
        .collect();
    let switcher = Row::new(pills)
        .with_gap(4.0)
        .with_align(Align::Center)
        .with_padding(Insets::xy(4.0, 0.0))
        .node()
        .height_px(BUTTON)
        .on_scroll(Msg::WorkspaceStep(-1), Msg::WorkspaceStep(1));
    let kind = match shell.layout {
        Layout::Tiling => DiagramKind::Tiling,
        Layout::Floating => DiagramKind::Floating,
    };
    let layout_label = match shell.layout {
        Layout::Tiling => "Window layout: Tiling",
        Layout::Floating => "Window layout: Floating",
    };
    let layout_button = taskbar_button(
        Node::diagram(Diagram::glyph(kind, 17, ColorToken::Text2)),
        0.0,
        false,
    )
    .width_px(BUTTON)
    .on_click(Msg::ToggleLayout)
    .semantics(
        crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button).with_label(layout_label),
    );
    let overview_button = taskbar_button(
        small_icon(IconName::TableCellsLarge, ColorToken::Text2, false),
        0.0,
        false,
    )
    .width_px(BUTTON)
    .on_click(Msg::OpenOverview)
    .semantics(
        crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button).with_label("Overview"),
    );
    let left = Row::new(vec![
        switcher,
        Row::new(vec![Node::divider(Divider::vertical().with_length(24.0))])
            .with_padding(Insets::xy(6.0, 0.0))
            .node(),
        layout_button,
        overview_button,
    ])
    .with_gap(GAP)
    .with_align(Align::Center)
    .node()
    .width_px(side);

    // The apps are placed by hand so they can slide while one is reordered.
    // The dragged app goes last, on top of the ones it passes.
    let positions = drawn_positions(shell, &items, std::time::Instant::now());
    let dragged = shell
        .taskbar_drag
        .as_ref()
        .filter(|drag| drag.moved)
        .and_then(|drag| items.iter().position(|item| item.key == drag.key));
    let mut placed: Vec<Node<Msg>> = vec![start.stack_position(Point::new(0.0, 0.0))];
    let mut on_top = None;
    for (index, (node, x)) in centre.into_iter().zip(positions).enumerate() {
        let node = node.stack_position(Point::new(x, 0.0));
        if Some(index) == dragged {
            on_top = Some(node);
        } else {
            placed.push(node);
        }
    }
    placed.extend(on_top);
    let centre = Node::stack(Stack::new(placed).with_align(Align::Start, Align::Start))
        .width_px(centre_width(items.len()))
        .height_px(BUTTON);

    // Right: tray apps, reading indicator, block sleep, usage, status, and clock.
    let mut right_items = Vec::new();
    if let Some(tray) = &shell.tray {
        for item in tray.visible_items() {
            right_items.push(tray_item_button(item));
        }
    }
    right_items.extend(reading_indicator(shell));
    let show_desktop_strip = taskbar_button(
        Node::divider(Divider::vertical().with_length(18.0)),
        0.0,
        false,
    )
    .width_px(24.0)
    .on_click(Msg::ShowDesktop)
    .semantics(
        crystal_ui::a11y::Semantics::role(crystal_ui::a11y::Role::Button)
            .with_label("Show desktop"),
    );
    right_items.extend([
        block_sleep_button(shell),
        usage_button(shell),
        status_button(shell),
        clock_button(shell),
        show_desktop_strip,
    ]);
    let right = Row::new(right_items)
        .with_gap(GAP)
        .with_align(Align::Center)
        .with_justify(Justify::End)
        .node()
        .width_px(side);

    floating_bar(
        Row::new(vec![left, centre, right])
            .with_align(Align::Center)
            .node(),
    )
}

/// Another display's taskbar: Start and the apps open there, centred.
fn extra_bar(start: Node<Msg>, apps: Vec<Node<Msg>>, side: f32) -> Node<Msg> {
    let count = apps.len();
    let placed = std::iter::once(start.stack_position(Point::new(0.0, 0.0)))
        .chain(
            apps.into_iter()
                .enumerate()
                .map(|(slot, node)| node.stack_position(Point::new(slot_x(slot), 0.0))),
        )
        .collect();
    let centre = Node::stack(Stack::new(placed).with_align(Align::Start, Align::Start))
        .width_px(centre_width(count))
        .height_px(BUTTON);
    let spacer = || Node::column(Vec::new()).width_px(side);
    floating_bar(
        Row::new(vec![spacer(), centre, spacer()])
            .with_align(Align::Center)
            .node(),
    )
}

/// The taskbar's floating glass around `content`, at the surface's foot.
fn floating_bar(content: Node<Msg>) -> Node<Msg> {
    let bar = Node::panel_box(
        PanelBox::new(content)
            .with_radii(Radii::uniform(Theme::TASKBAR_RADIUS as f32))
            .with_padding(Insets::xy(PADDING, 0.0))
            .with_glass(WidgetGlass::Glass { floating: true }),
    )
    .height_px(Theme::TASKBAR_HEIGHT as f32)
    .fill_width();
    let margin = Theme::TASKBAR_MARGIN as f32;
    let top = TASKBAR_SURFACE_HEIGHT as f32 - Theme::TASKBAR_HEIGHT as f32 - margin;
    Column::new(vec![bar])
        .with_padding(Insets::new(top, margin, margin, margin))
        .node()
}

/// Top status strip shown on phones (`PHONE_STATUS_HEIGHT`): time (+ unread
/// dot/count) on the left opening the notification centre, DND/Wi-Fi/battery
/// on the right opening Quick Settings.
pub fn status_strip_view(shell: &Shell) -> Node<Msg> {
    if shell.output.0 == 0 {
        return Node::column(Vec::new());
    }
    let time_text = if shell.unread() > 0 {
        format!("{}  •{}", shell.status.clock, shell.unread())
    } else {
        shell.status.clock.clone()
    };
    let left = status_strip_button(
        Row::new(vec![Node::label(
            Label::new(time_text).with_style(TextStyle::label().with_tabular(true)),
        )])
        .with_align(Align::Center)
        .node(),
    )
    .on_click(Msg::ClockButton);

    let quick = shell.quick();
    let mut right_icons = Vec::new();
    if quick.block_sleep {
        right_icons.push(small_icon(IconName::Eye, ColorToken::Accent, false));
    }
    if quick.do_not_disturb {
        right_icons.push(small_icon(IconName::Moon, ColorToken::Text2, false));
    }
    right_icons.push(small_icon(
        IconName::Wifi,
        ColorToken::Text,
        !shell.wifi_on() || shell.status.network.is_none(),
    ));
    if shell.vpn_on() {
        right_icons.push(small_icon(IconName::ShieldHalved, ColorToken::Text, false));
    }
    if let Some(battery) = shell.status.battery {
        right_icons.push(battery_indicator(battery, quick.power_saver));
    }
    let right = status_strip_button(
        Row::new(right_icons)
            .with_gap(6.0)
            .with_align(Align::Center)
            .node(),
    )
    .on_click(Msg::StatusButton);

    status_strip(left, right)
}

/// Where an app's right-click menu goes: centred over its cell, 8px above
/// the taskbar or phone dock.
pub fn app_menu_anchor(shell: &Shell, key: &str) -> Point {
    let items = items(shell);
    let index = items.iter().position(|item| item.key == key).unwrap_or(0);
    let cell_x = if shell.compact() {
        let centre_start = (shell.output.0 as f32 - centre_width(items.len())) * 0.5;
        centre_start + BUTTON + GAP + index as f32 * (CELL + GAP)
    } else {
        let side = side_width(shell.output.0, items.len());
        Theme::TASKBAR_MARGIN as f32 + PADDING + side + BUTTON + GAP + index as f32 * (CELL + GAP)
    };
    let centre = cell_x + CELL * 0.5;
    Point::new(
        centre,
        shell.output.1.saturating_sub(Theme::TASKBAR_RESERVE) as f32,
    )
}

/// Where a system tray app's menu goes: above its icon in the right tray group.
pub fn tray_menu_anchor(shell: &Shell, key: &str) -> Point {
    let items: Vec<&str> = shell
        .tray
        .as_ref()
        .map(|tray| tray.visible_items().map(|item| item.key.as_str()).collect())
        .unwrap_or_default();
    let count = items.len().max(1);
    let index = items.iter().position(|&item| item == key).unwrap_or(0);
    let right_edge = shell.output.0 as f32 - Theme::TASKBAR_MARGIN as f32 - PADDING;
    let built_in_tray_width = 340.0;
    let offset_from_right = built_in_tray_width + (count - 1 - index) as f32 * (32.0 + GAP) + 16.0;
    let centre = (right_edge - offset_from_right).max(Theme::TASKBAR_MARGIN as f32 + 16.0);
    Point::new(
        centre,
        shell.output.1.saturating_sub(Theme::TASKBAR_RESERVE) as f32,
    )
}
