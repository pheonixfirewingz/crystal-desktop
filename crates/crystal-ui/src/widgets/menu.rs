//! Shared desktop context menus and compact action sheets.

use crate::anim::{MotionPolicy, Tween};
use crate::event::{Breakpoint, Key, KeyEvent};
use crate::geom::{Insets, Point, Radii, Rect, Size};
use crate::icon::IconName;
use crate::layout::{Align, Column, Justify, PanelBox, PressStyle, Row, Scroll, Stack};
use crate::text::{FontWeight, TextRole, TextStyle, view_text_width};
use crate::theme::ColorToken;
use crate::tree::Node;
use crate::widgets::overlays::{Tooltip, glass, placed, scrim};
use crate::widgets::{Divider, Icon, Label, menu_separator};
use std::time::{Duration, Instant};

pub const CONTEXT_MENU_MIN_WIDTH: f32 = 220.0;
const MAX_WIDTH: f32 = 320.0;
const MARGIN: f32 = 8.0;
const PADDING: f32 = 6.0;
const DESKTOP_ROW: f32 = 32.0;
const SHEET_ROW: f32 = 50.0;

/// Sizes below grow with the text (`control_scale`); layout, popup
/// sizing, and focus scrolling all use these so they agree.
fn g() -> f32 {
    crate::text::control_scale()
}

fn desktop_row() -> f32 {
    18.0 * g() + (DESKTOP_ROW - 18.0)
}

fn sheet_row() -> f32 {
    SHEET_ROW * g()
}
const SHEET_DURATION: Duration = Duration::from_millis(260);
const SCRIM_DURATION: Duration = Duration::from_millis(220);
const PAGE_DURATION: Duration = Duration::from_millis(220);
const MAX_LEVELS: usize = 8;

#[derive(Clone, Debug)]
pub struct MenuSpec<Msg> {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub icon: Option<IconName>,
    pub strip: Vec<MenuAction<Msg>>,
    pub items: Vec<MenuItem<Msg>>,
}

impl<Msg> MenuSpec<Msg> {
    pub fn new(items: Vec<MenuItem<Msg>>) -> Self {
        Self {
            title: None,
            subtitle: None,
            icon: None,
            strip: Vec::new(),
            items,
        }
    }

    pub fn with_header(mut self, title: impl Into<String>, icon: IconName) -> Self {
        self.title = Some(title.into());
        self.icon = Some(icon);
        self
    }
}

#[derive(Clone, Debug)]
pub struct MenuAction<Msg> {
    pub label: String,
    pub glyph: Option<IconName>,
    pub shortcut: Option<String>,
    pub checked: bool,
    pub disabled: bool,
    pub danger: bool,
    pub in_strip: bool,
    pub msg: Msg,
}

impl<Msg> MenuAction<Msg> {
    pub fn new(label: impl Into<String>, glyph: Option<IconName>, msg: Msg) -> Self {
        Self {
            label: label.into(),
            glyph,
            shortcut: None,
            checked: false,
            disabled: false,
            danger: false,
            in_strip: false,
            msg,
        }
    }

    pub fn with_shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    pub fn destructive(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }
}

#[derive(Clone, Debug)]
pub enum MenuItem<Msg> {
    Action(MenuAction<Msg>),
    Submenu {
        label: String,
        glyph: Option<IconName>,
        items: Vec<Self>,
    },
    Separator,
}

impl<Msg> From<MenuAction<Msg>> for MenuItem<Msg> {
    fn from(action: MenuAction<Msg>) -> Self {
        Self::Action(action)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Strip(usize),
    Row(usize),
    Back,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuTarget {
    level: usize,
    slot: Slot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuEvent {
    Select(MenuTarget),
    Hover(MenuTarget),
    Leave(MenuTarget),
    Dismiss,
    Inside,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuResult<Msg> {
    Ignored,
    Changed,
    Dismiss,
    Action(Msg),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MenuAnchor {
    Point(Point),
    Above(Point),
}

/// Interaction and animation state shared by both presentations. Owns only
/// the active submenu path and selection, so inactive pages need no UI tree.
#[derive(Clone, Debug)]
pub struct MenuState<Msg> {
    spec: MenuSpec<Msg>,
    breakpoint: Breakpoint,
    anchor: MenuAnchor,
    path: Vec<usize>,
    focus: Option<MenuTarget>,
    hover: Option<MenuTarget>,
    motion: (Tween, Tween),
    sampled_at: Instant,
}

impl<Msg: Clone> MenuState<Msg> {
    pub fn new(
        spec: MenuSpec<Msg>,
        breakpoint: Breakpoint,
        anchor: MenuAnchor,
        now: Instant,
        policy: MotionPolicy,
    ) -> Self {
        let duration = if breakpoint == Breakpoint::Compact {
            SHEET_DURATION
        } else {
            Duration::ZERO
        };
        Self {
            spec,
            breakpoint,
            anchor,
            path: Vec::new(),
            focus: None,
            hover: None,
            motion: (
                Tween::start(0.0, 1.0, now, duration, policy),
                Tween::settled(0.0),
            ),
            sampled_at: now,
        }
    }

    pub fn next_deadline(&self, policy: MotionPolicy) -> Option<Instant> {
        [self.motion.0, self.motion.1]
            .into_iter()
            .filter(|motion| motion.is_active(self.sampled_at))
            .filter_map(|motion| motion.end_time())
            .min()
            .map(|end| {
                if policy.enabled() {
                    end.min(self.sampled_at + policy.frame_interval())
                } else {
                    self.sampled_at
                }
            })
    }

    pub fn advance(&mut self, now: Instant, policy: MotionPolicy) -> bool {
        if self.next_deadline(policy).is_none_or(|frame| now < frame) {
            return false;
        }
        self.sampled_at = now;
        if !policy.enabled() {
            self.motion = (Tween::settled(1.0), Tween::settled(0.0));
        }
        true
    }

    fn items(&self, level: usize) -> &[MenuItem<Msg>] {
        let mut items = self.spec.items.as_slice();
        for &i in &self.path[..level] {
            let MenuItem::Submenu { items: sub, .. } = &items[i] else {
                unreachable!("menu path entry {i} is not a submenu")
            };
            items = sub;
        }
        items
    }

    fn strip(&self, level: usize) -> &[MenuAction<Msg>] {
        if level == 0 { &self.spec.strip } else { &[] }
    }

    /// Emit dividers only between surviving groups.
    fn rows(&self, level: usize) -> impl Iterator<Item = (usize, &MenuItem<Msg>)> {
        let mut previous = false;
        let mut separator = None;
        let has_strip = !self.strip(level).is_empty();
        self.items(level)
            .iter()
            .enumerate()
            .flat_map(move |(i, item)| match item {
                MenuItem::Action(action) if action.in_strip && has_strip => [None, None],
                MenuItem::Separator => {
                    if previous {
                        separator = Some((i, item));
                    }
                    [None, None]
                }
                _ => {
                    previous = true;
                    [separator.take(), Some((i, item))]
                }
            })
            .flatten()
    }

    fn row_top(&self, level: usize, row: usize, compact: bool) -> f32 {
        let strip = self.strip(level);
        let lines = strip.len().div_ceil(4) as f32;
        let before = if !compact {
            lines * 34.0 * g() + if lines > 0.0 { 9.0 } else { 0.0 }
        } else if level > 0 {
            sheet_row() + 6.0
        } else {
            let header = if self.spec.title.is_some() {
                65.0 * g()
            } else {
                0.0
            };
            header
                + if lines > 0.0 {
                    lines * 60.0 * g() + 21.0 + 8.0 * (lines - 1.0)
                } else {
                    0.0
                }
        };
        before
            + self
                .rows(level)
                .take_while(|(i, _)| *i != row)
                .map(|(_, item)| row_height(item, compact))
                .sum::<f32>()
    }

    fn reveal(&self, level: usize, compact: bool) -> Option<(f32, f32)> {
        let focus = self.focus.filter(|focus| focus.level == level)?;
        let range = match focus.slot {
            Slot::Back => (0.0, sheet_row()),
            Slot::Cancel => return None,
            Slot::Strip(i) if compact => {
                let header = if self.spec.title.is_some() {
                    65.0 * g()
                } else {
                    0.0
                };
                let y = header + 10.0 + (i / 4) as f32 * 68.0 * g();
                (y, y + 60.0 * g())
            }
            Slot::Strip(i) => ((i / 4) as f32 * 34.0 * g(), (i / 4 + 1) as f32 * 34.0 * g()),
            Slot::Row(i) => {
                let y = self.row_top(level, i, compact);
                (y, y + row_height(&self.items(level)[i], compact))
            }
        };
        Some(range)
    }

    fn targets(&self, level: usize) -> Vec<MenuTarget> {
        let compact = self.breakpoint == Breakpoint::Compact;
        let strip = self
            .strip(level)
            .iter()
            .enumerate()
            .filter(|(_, action)| !action.disabled)
            .map(|(i, _)| Slot::Strip(i));
        let rows = self.rows(level).filter_map(|(i, item)| match item {
            MenuItem::Action(action) if !action.disabled => Some(Slot::Row(i)),
            MenuItem::Submenu { items, .. } if !items.is_empty() && level + 1 < MAX_LEVELS => {
                Some(Slot::Row(i))
            }
            _ => None,
        });
        (compact && level > 0)
            .then_some(Slot::Back)
            .into_iter()
            .chain(strip)
            .chain(rows)
            .chain(compact.then_some(Slot::Cancel))
            .map(|slot| MenuTarget { level, slot })
            .collect()
    }

    fn slide(&mut self, direction: f32, now: Instant, policy: MotionPolicy) {
        if self.breakpoint == Breakpoint::Compact {
            self.motion.1 = Tween::start(direction, 0.0, now, PAGE_DURATION, policy);
            self.sampled_at = now;
        }
    }

    fn back(&mut self, now: Instant, policy: MotionPolicy) -> MenuResult<Msg> {
        let Some(i) = self.path.pop() else {
            return MenuResult::Ignored;
        };
        self.focus = Some(MenuTarget {
            level: self.path.len(),
            slot: Slot::Row(i),
        });
        self.hover = None;
        self.slide(-1.0, now, policy);
        MenuResult::Changed
    }

    pub fn update(
        &mut self,
        event: MenuEvent,
        now: Instant,
        policy: MotionPolicy,
    ) -> MenuResult<Msg> {
        let compact = self.breakpoint == Breakpoint::Compact;
        match event {
            MenuEvent::Dismiss => MenuResult::Dismiss,
            MenuEvent::Inside => MenuResult::Ignored,
            MenuEvent::Leave(target) if self.hover == Some(target) => {
                self.hover = None;
                MenuResult::Changed
            }
            MenuEvent::Leave(_) => MenuResult::Ignored,
            MenuEvent::Hover(target) | MenuEvent::Select(target) => {
                if target.level > self.path.len() || (compact && target.level != self.path.len()) {
                    return MenuResult::Ignored;
                }
                let hovering = matches!(event, MenuEvent::Hover(_));
                if hovering && (compact || self.hover == Some(target)) {
                    return MenuResult::Ignored;
                }
                let mut submenu = false;
                match target.slot {
                    Slot::Back => return self.back(now, policy),
                    Slot::Cancel => return MenuResult::Dismiss,
                    Slot::Strip(i) => {
                        if let Some(action) = self.strip(target.level).get(i)
                            && !action.disabled
                            && !hovering
                        {
                            return MenuResult::Action(action.msg.clone());
                        }
                    }
                    Slot::Row(i) => match self.items(target.level).get(i) {
                        Some(MenuItem::Action(action)) if !action.disabled && !hovering => {
                            return MenuResult::Action(action.msg.clone());
                        }
                        Some(MenuItem::Submenu { items, .. }) => {
                            submenu = !items.is_empty() && target.level + 1 < MAX_LEVELS;
                        }
                        _ => {}
                    },
                }
                if hovering {
                    self.hover = Some(target);
                    self.focus = None;
                }
                if submenu && let Slot::Row(i) = target.slot {
                    if self.path.get(target.level) != Some(&i) {
                        self.path.truncate(target.level);
                        self.path.push(i);
                        self.hover = None;
                        self.slide(1.0, now, policy);
                    }
                    if !hovering {
                        self.focus = self.targets(target.level + 1).first().copied();
                    }
                } else if hovering {
                    self.path.truncate(target.level);
                } else {
                    return MenuResult::Ignored;
                }
                MenuResult::Changed
            }
        }
    }

    pub fn key(&mut self, event: &KeyEvent, now: Instant, policy: MotionPolicy) -> MenuResult<Msg> {
        if !event.pressed
            || event.modifiers.ctrl
            || event.modifiers.alt
            || event.modifiers.super_key
        {
            return MenuResult::Ignored;
        }
        let level = self.path.len();
        let targets = self.targets(level);
        let focus = self
            .focus
            .and_then(|focus| targets.iter().position(|t| *t == focus));
        let selected = self.focus.filter(|focus| focus.level == level);
        let next = match event.key {
            Key::Escape => return MenuResult::Dismiss,
            Key::Left | Key::Backspace if level > 0 => return self.back(now, policy),
            Key::Enter | Key::Space | Key::Right => {
                let Some(target) = selected else {
                    return MenuResult::Ignored;
                };
                if event.key == Key::Right {
                    let Slot::Row(i) = target.slot else {
                        return MenuResult::Ignored;
                    };
                    if !matches!(self.items(level).get(i), Some(MenuItem::Submenu { .. })) {
                        return MenuResult::Ignored;
                    }
                }
                return self.update(MenuEvent::Select(target), now, policy);
            }
            _ if targets.is_empty() => return MenuResult::Ignored,
            Key::Home => 0,
            Key::End => targets.len() - 1,
            Key::Tab if event.modifiers.shift => focus
                .filter(|i| *i > 0)
                .map_or(targets.len() - 1, |i| i - 1),
            Key::Up => focus
                .filter(|i| *i > 0)
                .map_or(targets.len() - 1, |i| i - 1),
            Key::Down | Key::Tab => focus.map_or(0, |i| (i + 1) % targets.len()),
            _ => return MenuResult::Ignored,
        };
        self.hover = None;
        self.focus = Some(targets[next]);
        MenuResult::Changed
    }

    pub fn view<M: Clone>(&self, viewport: Size, send: fn(MenuEvent) -> M) -> Node<M> {
        if self.breakpoint == Breakpoint::Compact {
            ActionSheet::view(self, viewport, send)
        } else {
            ContextMenu::view(self, viewport, send)
        }
    }
}

#[derive(Debug)]
pub struct ContextMenu;

impl ContextMenu {
    pub fn view<Msg: Clone, M: Clone>(
        state: &MenuState<Msg>,
        viewport: Size,
        send: fn(MenuEvent) -> M,
    ) -> Node<M> {
        let mut layers =
            vec![scrim(0.0, send(MenuEvent::Dismiss)).on_secondary(send(MenuEvent::Dismiss))];
        let mut parent = Rect::ZERO;
        let mut tooltip = None;
        for level in 0..=state.path.len() {
            let strip = state.strip(level);
            let rows = state.rows(level);
            let width = context_width(strip.len(), state.rows(level))
                .min((viewport.width - MARGIN * 2.0).max(0.0));
            let has_rows = state.rows(level).next().is_some();
            let strip_height = strip.len().div_ceil(4) as f32 * 34.0 * g()
                + if !strip.is_empty() && has_rows {
                    9.0
                } else {
                    0.0
                };
            let natural_height = strip_height
                + rows.map(|(_, item)| row_height(item, false)).sum::<f32>()
                + PADDING * 2.0;
            let height = natural_height.min((viewport.height - MARGIN * 2.0).max(0.0));
            let (x, y) = if level == 0 {
                match state.anchor {
                    MenuAnchor::Point(p) => (p.x, p.y),
                    MenuAnchor::Above(p) => (p.x - width * 0.5, p.y - height),
                }
            } else {
                let right = parent.right() - 4.0;
                let x = if right + width <= viewport.width - MARGIN {
                    right
                } else {
                    parent.x - width + 4.0
                };
                let row_y = state.row_top(level - 1, state.path[level - 1], false);
                let y = parent.y + row_y.min((parent.height - desktop_row() - PADDING).max(0.0));
                (x, y)
            };
            let x = clamp_inside(x, viewport.width, width);
            let y = clamp_inside(y, viewport.height, height);
            parent = Rect::new(x, y, width, height);

            let mut content = strip_rows(state, level, false, send);
            if !strip.is_empty() && has_rows {
                content.push(menu_separator());
            }
            content.extend(
                state
                    .rows(level)
                    .map(|(i, item)| menu_row(state, level, i, item, false, send)),
            );
            let mut body = Node::column(content).fill_width();
            if height < natural_height {
                body = Node::scroll(Scroll::vertical(body).with_reveal(state.reveal(level, false)))
                    .fill_width();
            }
            let card = glass(body, 14.0, Insets::all(PADDING))
                .width_px(width)
                .height_px(height)
                .on_hover(send(MenuEvent::Inside), send(MenuEvent::Inside))
                .semantics(crate::a11y::Semantics::role(crate::a11y::Role::Menu));
            layers.push(placed(card, x, y).key(format!("context-{level}").as_str()));
            let target = state.hover.or(state.focus);
            if let Some(MenuTarget {
                level: active,
                slot: Slot::Strip(i),
            }) = target
                && active == level
                && let Some(action) = strip.get(i)
            {
                let text = match &action.shortcut {
                    Some(shortcut) => format!("{} ({shortcut})", action.label),
                    None => action.label.clone(),
                };
                let cell = width - PADDING * 2.0;
                let count = (strip.len() - i / 4 * 4).min(4);
                let step = (cell - 44.0 * g()) / count.saturating_sub(1).max(1) as f32;
                let center = x + PADDING + 22.0 * g() + (i % 4) as f32 * step;
                let top = y + PADDING + (i / 4 + 1) as f32 * 34.0 * g();
                tooltip = Some(Tooltip::view(text, Point::new(center, top), viewport));
            }
        }
        // Stable, zero-size slots keep hover changes from invalidating the viewport.
        let empty = || placed(Node::column(Vec::new()), 0.0, 0.0);
        for level in state.path.len() + 1..MAX_LEVELS {
            layers.push(empty().key(format!("context-{level}").as_str()));
        }
        layers.push(tooltip.unwrap_or_else(empty).key("context-tooltip"));
        Node::stack(Stack::new(layers).with_align(Align::Stretch, Align::Stretch))
    }
}

#[derive(Debug)]
pub struct ActionSheet;

impl ActionSheet {
    pub fn view<Msg: Clone, M: Clone>(
        state: &MenuState<Msg>,
        viewport: Size,
        send: fn(MenuEvent) -> M,
    ) -> Node<M> {
        let level = state.path.len();
        let strip = state.strip(level);
        let mut content = Vec::new();
        let mut natural_height = 0.0;
        if level > 0 {
            let MenuItem::Submenu { label, .. } = &state.items(level - 1)[state.path[level - 1]]
            else {
                unreachable!("menu path entry {} is not a submenu", state.path[level - 1])
            };
            let target = MenuTarget {
                level,
                slot: Slot::Back,
            };
            content.push(
                control(
                    Row::new(vec![
                        glyph(IconName::ChevronLeft, 14.0, ColorToken::Accent),
                        text(
                            label,
                            TextStyle::subhead().with_weight(FontWeight::Regular),
                            ColorToken::Accent,
                        ),
                    ])
                    .with_gap(10.0)
                    .with_align(Align::Center)
                    .node(),
                    sheet_row(),
                    0.0,
                    Insets::xy(18.0, 0.0),
                    state.focus == Some(target),
                )
                .on_click(send(MenuEvent::Select(target))),
            );
            natural_height += sheet_row() + 6.0;
            content.push(group_band());
        } else if let Some(title) = &state.spec.title {
            content.push(
                header(title, state.spec.subtitle.as_deref(), state.spec.icon)
                    .padding(Insets::xy(16.0, 14.0))
                    .height_px(64.0 * crate::text::control_scale()),
            );
            natural_height += 65.0 * g();
            content.push(Node::divider(Divider::horizontal()));
        }
        if !strip.is_empty() {
            let buttons = strip_rows(state, level, true, send);
            natural_height += buttons.len() as f32 * 60.0 * g()
                + 20.0
                + 8.0 * buttons.len().saturating_sub(1) as f32
                + 1.0;
            content.push(
                Column::new(buttons)
                    .with_gap(8.0)
                    .with_padding(Insets::xy(12.0, 10.0))
                    .node(),
            );
            content.push(Node::divider(Divider::horizontal()));
        }
        let mut group_start = true;
        for (i, item) in state.rows(level) {
            if !group_start && !matches!(item, MenuItem::Separator) {
                // Draw an inset rule without increasing the 50px row pitch.
                let row = menu_row(state, level, i, item, true, send);
                content.push(
                    Node::stack(
                        Stack::new(vec![row, Node::divider(Divider::horizontal())])
                            .with_align(Align::Stretch, Align::Start),
                    )
                    .height_px(sheet_row()),
                );
            } else {
                content.push(menu_row(state, level, i, item, true, send));
            }
            natural_height += row_height(item, true);
            group_start = matches!(item, MenuItem::Separator);
        }
        let width = (viewport.width - MARGIN * 2.0).max(0.0);
        let height = natural_height.min((viewport.height - 122.0).max(0.0));
        let open = state.motion.0.value(state.sampled_at);
        let scrim_progress = Tween {
            duration: state.motion.0.duration.min(SCRIM_DURATION),
            ..state.motion.0
        }
        .value(state.sampled_at);
        let slide = (1.0 - open) * (height + 78.0);
        let y = viewport.height - MARGIN - 54.0 - 8.0 - height + slide;
        let page_x = width * state.motion.1.value(state.sampled_at);
        let cancel_target = MenuTarget {
            level,
            slot: Slot::Cancel,
        };
        let card = glass(
            Node::scroll(
                Scroll::vertical(Node::column(content).fill_width())
                    .with_reveal(state.reveal(level, true)),
            )
            .fill_width(),
            18.0,
            Insets::ZERO,
        )
        .width_px(width)
        .height_px(height)
        .on_hover(send(MenuEvent::Inside), send(MenuEvent::Inside))
        .semantics(crate::a11y::Semantics::role(crate::a11y::Role::Menu));
        let cancel = glass(
            Node::label(
                Label::new("Cancel")
                    .accent()
                    .with_style(TextStyle::subhead().with_align(crate::text::TextAlign::Center)),
            )
            .fill_width(),
            16.0,
            Insets::ZERO,
        )
        .width_px(width)
        .height_px(54.0 * crate::text::control_scale())
        .on_click(send(MenuEvent::Select(cancel_target)));
        let cancel = focus_box(cancel, 16.0, state.focus == Some(cancel_target));
        Node::stack(
            Stack::new(vec![
                scrim(0.3 * scrim_progress, send(MenuEvent::Dismiss)),
                placed(card, MARGIN + page_x, y),
                placed(cancel, MARGIN, y + height + 8.0),
            ])
            .with_align(Align::Stretch, Align::Stretch),
        )
    }
}

fn clamp_inside(pos: f32, extent: f32, size: f32) -> f32 {
    pos.clamp(MARGIN, (extent - size - MARGIN).max(MARGIN))
}

/// Desktop menu row label and shortcut sizes, shared by drawing and sizing.
const LABEL_SIZE: f32 = TextRole::Body.logical_size();
const SHORTCUT_SIZE: f32 = TextRole::Note.logical_size();

fn context_width<'a, Msg: 'a>(
    strip: usize,
    rows: impl Iterator<Item = (usize, &'a MenuItem<Msg>)>,
) -> f32 {
    let natural = rows
        .filter_map(|(_, item)| match item {
            MenuItem::Action(a) => Some(
                view_text_width(&a.label, LABEL_SIZE)
                    + a.shortcut
                        .as_ref()
                        .map_or(0.0, |s| view_text_width(s, SHORTCUT_SIZE)),
            ),
            MenuItem::Submenu { label, .. } => Some(view_text_width(label, LABEL_SIZE) + 10.0),
            MenuItem::Separator => None,
        })
        .fold(0.0, f32::max);
    let cells = strip.min(4);
    let strip_width =
        cells as f32 * 44.0 * g() + cells.saturating_sub(1) as f32 * 2.0 + PADDING * 2.0;
    (natural + 68.0 * g()).max(strip_width).clamp(
        super::settings::content_width(CONTEXT_MENU_MIN_WIDTH),
        super::settings::content_width(MAX_WIDTH),
    )
}

fn row_height<Msg>(item: &MenuItem<Msg>, compact: bool) -> f32 {
    match (item, compact) {
        (MenuItem::Separator, true) => 6.0,
        (MenuItem::Separator, false) => 9.0,
        (_, true) => sheet_row(),
        (_, false) => desktop_row(),
    }
}

fn group_band<M>() -> Node<M> {
    Node::panel_box(PanelBox::new(Node::column(Vec::new())).with_background(ColorToken::Hover))
        .height_px(6.0)
        .fill_width()
}

fn action_color<Msg>(action: &MenuAction<Msg>) -> ColorToken {
    match (action.danger, action.disabled) {
        (true, true) => ColorToken::DisabledError,
        (false, true) => ColorToken::DisabledText,
        (true, false) => ColorToken::Error,
        (false, false) => ColorToken::Text,
    }
}

fn strip_rows<Msg: Clone, M: Clone>(
    state: &MenuState<Msg>,
    level: usize,
    compact: bool,
    send: fn(MenuEvent) -> M,
) -> Vec<Node<M>> {
    state
        .strip(level)
        .chunks(4)
        .enumerate()
        .map(|(line, actions)| {
            let buttons = actions
                .iter()
                .enumerate()
                .map(|(i, action)| {
                    let target = MenuTarget {
                        level,
                        slot: Slot::Strip(line * 4 + i),
                    };
                    let color = action_color(action);
                    let icon = glyph(
                        action.glyph.unwrap_or(IconName::CircleInfo),
                        if compact { 18.0 } else { 15.0 },
                        color,
                    );
                    let mut button = if compact {
                        let children = vec![icon, text(&action.label, TextStyle::small(), color)];
                        Node::panel_box(
                            PanelBox::new(
                                Column::new(children)
                                    .with_align(Align::Center)
                                    .with_justify(Justify::Center)
                                    .with_gap(6.0)
                                    .node(),
                            )
                            .with_radii(Radii::uniform(12.0))
                            .with_border(ColorToken::Edge)
                            .with_background(ColorToken::WindowPanel),
                        )
                        .height_px(60.0 * crate::text::control_scale())
                        .grow(1.0)
                    } else {
                        control(
                            Node::stack(
                                Stack::new(vec![icon]).with_align(Align::Center, Align::Center),
                            ),
                            34.0 * g(),
                            8.0,
                            Insets::ZERO,
                            false,
                        )
                        .width_px(44.0 * crate::text::control_scale())
                        .on_hover(
                            send(MenuEvent::Hover(target)),
                            send(MenuEvent::Leave(target)),
                        )
                    };
                    // Icon only outside the compact menu: the name is said here.
                    button = button.semantics(
                        crate::a11y::Semantics::role(crate::a11y::Role::MenuItem)
                            .with_label(&action.label),
                    );
                    if !action.disabled {
                        button = button.on_click(send(MenuEvent::Select(target)));
                    }
                    let button = focus_box(
                        button,
                        if compact { 12.0 } else { 8.0 },
                        state.focus == Some(target),
                    );
                    if compact { button.grow(1.0) } else { button }
                })
                .collect();
            Row::new(buttons)
                .with_gap(if compact { 8.0 } else { 2.0 })
                .with_justify(if compact {
                    Justify::Start
                } else {
                    Justify::SpaceBetween
                })
                .node()
                .fill_width()
        })
        .collect()
}

fn menu_row<Msg: Clone, M: Clone>(
    state: &MenuState<Msg>,
    level: usize,
    i: usize,
    item: &MenuItem<Msg>,
    compact: bool,
    send: fn(MenuEvent) -> M,
) -> Node<M> {
    let target = MenuTarget {
        level,
        slot: Slot::Row(i),
    };
    let (label, icon, shortcut, color, disabled, sub) = match item {
        MenuItem::Separator => {
            return if compact {
                group_band()
            } else {
                menu_separator()
            };
        }
        MenuItem::Action(a) => (
            a.label.as_str(),
            if a.checked {
                Some(IconName::Check)
            } else {
                a.glyph
            },
            a.shortcut.as_deref(),
            action_color(a),
            a.disabled,
            false,
        ),
        MenuItem::Submenu {
            label,
            glyph,
            items,
        } => {
            let disabled = items.is_empty() || level + 1 >= MAX_LEVELS;
            (
                label.as_str(),
                *glyph,
                None,
                if disabled {
                    ColorToken::DisabledText
                } else {
                    ColorToken::Text
                },
                disabled,
                true,
            )
        }
    };
    let hint_color = if disabled {
        ColorToken::DisabledHint
    } else {
        ColorToken::Text3
    };
    let mut children = Vec::new();
    if !compact {
        children.push(icon.map_or_else(
            || Node::column(Vec::new()).width_px(16.0 * crate::text::control_scale()),
            |name| glyph(name, 16.0, color),
        ));
    }
    children.push(
        text(
            label,
            if compact {
                TextStyle::subhead().with_weight(FontWeight::Regular)
            } else {
                TextStyle::body()
            },
            color,
        )
        .grow(1.0),
    );
    if sub {
        children.push(glyph(
            IconName::ChevronRight,
            if compact { 14.0 } else { 10.0 },
            hint_color,
        ));
    } else if compact {
        if let Some(icon) = icon {
            children.push(glyph(icon, 16.0, color));
        }
    } else if let Some(shortcut) = shortcut {
        children.push(text(shortcut, TextStyle::note(), hint_color));
    }
    let mut panel = PanelBox::new(
        Row::new(children)
            .with_gap(10.0)
            .with_align(Align::Center)
            .node(),
    )
    .with_padding(Insets::xy(if compact { 18.0 } else { 10.0 }, 0.0))
    .with_radii(Radii::uniform(if compact { 0.0 } else { 8.0 }));
    if !disabled {
        panel = panel
            .pressable(PressStyle::Hover)
            .selected(state.path.get(level) == Some(&i));
    }
    let mut row = Node::panel_box(panel)
        .height_px(row_height(item, compact))
        .fill_width()
        .semantics(crate::a11y::Semantics::role(crate::a11y::Role::MenuItem));
    if !compact {
        row = row.on_hover(
            send(MenuEvent::Hover(target)),
            send(MenuEvent::Leave(target)),
        );
    }
    if !disabled {
        row = row.on_click(send(MenuEvent::Select(target)));
    }
    focus_box(
        row,
        if compact { 0.0 } else { 8.0 },
        state.focus == Some(target),
    )
}

fn focus_box<M>(node: Node<M>, radius: f32, focused: bool) -> Node<M> {
    Node::stack(
        Stack::new(if focused {
            vec![
                node,
                Node::panel_box(
                    PanelBox::new(Node::column(Vec::new()))
                        .with_radii(Radii::uniform(radius))
                        .with_border(ColorToken::Accent),
                ),
            ]
        } else {
            vec![node]
        })
        .with_align(Align::Stretch, Align::Stretch),
    )
}

pub(super) fn glyph<M>(name: IconName, size: f32, color: ColorToken) -> Node<M> {
    Node::icon(Icon::sized(name, size, color))
}

pub(super) fn text<M>(value: &str, style: TextStyle, color: ColorToken) -> Node<M> {
    Node::label(
        Label::new(value)
            .with_style(style)
            .ellipsis(true)
            .with_color(color),
    )
}

pub(super) fn header<M>(title: &str, subtitle: Option<&str>, icon: Option<IconName>) -> Node<M> {
    let mut labels = vec![Node::label(
        Label::new(title)
            .ellipsis(true)
            .with_style(TextStyle::subhead()),
    )];
    if let Some(subtitle) = subtitle {
        labels.push(text(subtitle, TextStyle::small(), ColorToken::Text2));
    }
    let mut children = Vec::new();
    if let Some(icon) = icon {
        children.push(Node::icon(
            Icon::new(icon)
                .with_size(26.0)
                .with_box_size(36.0)
                .with_color(ColorToken::Accent),
        ));
    }
    children.push(Node::column(labels).grow(1.0));
    Row::new(children)
        .with_gap(12.0)
        .with_align(Align::Center)
        .node()
        .fill_width()
}

pub(super) fn control<M>(
    child: Node<M>,
    height: f32,
    radius: f32,
    padding: Insets,
    selected: bool,
) -> Node<M> {
    Node::panel_box(
        PanelBox::new(child)
            .pressable(PressStyle::Hover)
            .selected(selected)
            .with_padding(padding)
            .with_radii(Radii::uniform(radius)),
    )
    .height_px(height)
    .fill_width()
}
